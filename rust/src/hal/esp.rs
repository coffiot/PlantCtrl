use crate::bail;
use crate::config::{NetworkConfig, PlantControllerConfig};
use crate::hal::{PLANT_COUNT, TIME_ACCESS};
use crate::log::{LogMessage, LOG_ACCESS};
use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::fat_error::{ContextExt, FatError, FatResult};
use crate::hal::little_fs2storage_adapter::LittleFs2Filesystem;
use alloc::borrow::ToOwned;
use alloc::string::ToString;
use alloc::sync::Arc;
use alloc::{format, string::String, vec::Vec};
use core::marker::PhantomData;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::str::FromStr;
use core::sync::atomic::Ordering;
use core::sync::atomic::Ordering::Relaxed;
use edge_dhcp::io::server::run;
use embassy_executor::Spawner;
use embassy_net::udp::UdpSocket;
use embassy_net::{DhcpConfig, Ipv4Cidr, Runner, Stack, StackResources, StaticConfigV4};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::{Mutex, MutexGuard};
use embassy_time::{Duration, Timer};
use embedded_storage::nor_flash::ReadNorFlash;
use esp_bootloader_esp_idf::ota::{Ota, OtaImageState};
use esp_bootloader_esp_idf::partitions::FlashRegion;
use esp_hal::gpio::{Input, InputConfig, Pull, RtcPinWithResistors};
use esp_hal::rng::Rng;
use esp_hal::rtc_cntl::{
    sleep::{TimerWakeupSource, WakeupLevel},
    Rtc,
};
use esp_hal::system::software_reset;
use esp_println::println;
use esp_storage::FlashStorage;
use esp_wifi::wifi::{
    AccessPointConfiguration, AccessPointInfo, AuthMethod, ClientConfiguration, Configuration,
    Interfaces, ScanConfig, ScanTypeConfig, WifiController, WifiDevice, WifiState,
};
use littlefs2::fs::Filesystem;
use littlefs2_core::{FileType, PathBuf, SeekFrom};
use log::{info, warn};
use portable_atomic::AtomicBool;
use smoltcp::socket::udp::PacketMetadata;
use smoltcp::wire::DnsQueryType;
use sntpc::{get_time, NtpContext, NtpTimestampGenerator};

#[esp_hal::ram(rtc_fast, persistent)]
static mut LAST_WATERING_TIMESTAMP: [i64; PLANT_COUNT] = [0; PLANT_COUNT];
#[esp_hal::ram(rtc_fast, persistent)]
static mut CONSECUTIVE_WATERING_PLANT: [u32; PLANT_COUNT] = [0; PLANT_COUNT];
#[esp_hal::ram(rtc_fast, persistent)]
static mut LOW_VOLTAGE_DETECTED: i8 = 0;
#[esp_hal::ram(rtc_fast, persistent)]
static mut RESTART_TO_CONF: i8 = 0;

const CONFIG_FILE: &str = "config.json";
const NTP_SERVER: &str = "pool.ntp.org";

#[derive(Serialize, Debug)]
pub struct FileInfo {
    filename: String,
    size: usize,
}

#[derive(Serialize, Debug)]
pub struct FileList {
    total: usize,
    used: usize,
    files: Vec<FileInfo>,
}

pub struct FileSystemSizeInfo {
    pub total_size: usize,
    pub used_size: usize,
    pub free_size: usize,
}

pub struct MqttClient<'a> {
    dummy: PhantomData<&'a ()>,
    //mqtt_client: EspMqttClient<'a>,
    base_topic: String,
}

#[derive(Copy, Clone, Default)]
struct Timestamp {
    stamp: DateTime<Utc>,
}

// Minimal esp-idf equivalent for gpio_hold on esp32c6 via ROM functions
extern "C" {
    fn gpio_pad_hold(gpio_num: u32);
    fn gpio_pad_unhold(gpio_num: u32);
}

#[inline(always)]
pub fn hold_enable(gpio_num: u8) {
    unsafe { gpio_pad_hold(gpio_num as u32) }
}

#[inline(always)]
pub fn hold_disable(gpio_num: u8) {
    unsafe { gpio_pad_unhold(gpio_num as u32) }
}

impl NtpTimestampGenerator for Timestamp {
    fn init(&mut self) {
        self.stamp = DateTime::default();
    }

    fn timestamp_sec(&self) -> u64 {
        self.stamp.timestamp() as u64
    }

    fn timestamp_subsec_micros(&self) -> u32 {
        self.stamp.timestamp_subsec_micros()
    }
}

pub struct Esp<'a> {
    pub fs: Arc<Mutex<CriticalSectionRawMutex, Filesystem<'static, LittleFs2Filesystem>>>,
    pub rng: Rng,
    //first starter (ap or sta will take these)
    pub interface_sta: Option<WifiDevice<'static>>,
    pub interface_ap: Option<WifiDevice<'static>>,
    pub controller: Arc<Mutex<CriticalSectionRawMutex, WifiController<'static>>>,

    //only filled, if a useable mqtt client with working roundtrip could be established
    pub(crate) mqtt_client: Option<MqttClient<'a>>,

    pub boot_button: Input<'a>,

    // RTC-capable GPIO used as external wake source (store the raw peripheral)
    pub wake_gpio1: esp_hal::peripherals::GPIO1<'static>,

    pub ota: Ota<'static, FlashStorage>,
    pub ota_next: &'static mut FlashRegion<'static, FlashStorage>,
}

// SAFETY: On this target we never move Esp across OS threads; the firmware runs single-core
// cooperative tasks with Embassy. All interior mutability of non-Send peripherals is gated
// behind &mut self or embassy_sync Mutex with CriticalSectionRawMutex, which does not rely on
// thread scheduling. Therefore it is sound to mark Esp as Send to satisfy trait object bounds
// (e.g., Box<dyn BoardInteraction + Send>). If you add fields that are accessed from multiple
// CPU cores/threads, reconsider this.
unsafe impl Send for Esp<'_> {}

pub struct IpInfo {
    pub(crate) ip: IpAddr,
    netmask: IpAddr,
    gateway: IpAddr,
}

macro_rules! mk_static {
    ($t:ty,$val:expr) => {{
        static STATIC_CELL: static_cell::StaticCell<$t> = static_cell::StaticCell::new();
        #[deny(unused_attributes)]
        let x = STATIC_CELL.uninit().write(($val));
        x
    }};
}

impl Esp<'_> {
    pub(crate) async fn delete_file(&self, filename: String) -> FatResult<()> {
        let file = PathBuf::try_from(filename.as_str()).unwrap();
        let access = self.fs.lock().await;
        access.remove(&*file)?;
        Ok(())
    }
    pub(crate) async fn write_file(
        &mut self,
        filename: String,
        offset: u32,
        buf: &[u8],
    ) -> Result<(), FatError> {
        let file = PathBuf::try_from(filename.as_str())?;
        let access = self.fs.lock().await;
        access.open_file_with_options_and_then(
            |options| options.read(true).write(true).create(true),
            &*file,
            |file| {
                file.seek(SeekFrom::Start(offset))?;
                file.write(buf)?;
                Ok(())
            },
        )?;
        Ok(())
    }

    pub async fn get_size(&mut self, filename: String) -> FatResult<usize> {
        let file = PathBuf::try_from(filename.as_str())?;
        let access = self.fs.lock().await;
        let data = access.metadata(&*file)?;
        Ok(data.len())
    }
    pub(crate) async fn get_file(
        &mut self,
        filename: String,
        chunk: u32,
    ) -> FatResult<([u8; 512], usize)> {
        use littlefs2::io::Error as lfs2Error;

        let file = PathBuf::try_from(filename.as_str())?;
        let access = self.fs.lock().await;
        let mut buf = [0_u8; 512];
        let mut read = 0;
        let offset = chunk * buf.len() as u32;
        access.open_file_with_options_and_then(
            |options| options.read(true),
            &*file,
            |file| {
                let length = file.len()? as u32;
                if length == 0 {
                    Err(lfs2Error::IO)
                } else if length > offset {
                    file.seek(SeekFrom::Start(offset))?;
                    read = file.read(&mut buf)?;
                    Ok(())
                } else {
                    //exactly at end, do nothing
                    Ok(())
                }
            },
        )?;
        Ok((buf, read))
    }

    pub(crate) fn get_ota_slot(&mut self) -> String {
        match self.ota.current_slot() {
            Ok(slot) => {
                format!("{:?}", slot)
            }
            Err(err) => {
                format!("{:?}", err)
            }
        }
    }

    pub(crate) fn get_ota_state(&mut self) -> String {
        match self.ota.current_ota_state() {
            Ok(state) => {
                format!("{:?}", state)
            }
            Err(err) => {
                format!("{:?}", err)
            }
        }
    }

    // let current = ota.current_slot()?;
    // println!(
    //     "current image state {:?} (only relevant if the bootloader was built with auto-rollback support)",
    //     ota.current_ota_state()
    // );
    // println!("current {:?} - next {:?}", current, current.next());
    // let ota_state = ota.current_ota_state()?;

    pub(crate) fn mode_override_pressed(&mut self) -> bool {
        self.boot_button.is_low()
    }

    pub(crate) async fn sntp(
        &mut self,
        _max_wait_ms: u32,
        stack: Stack<'_>,
    ) -> FatResult<DateTime<Utc>> {
        println!("start sntp");
        let mut rx_meta = [PacketMetadata::EMPTY; 16];
        let mut rx_buffer = [0; 4096];
        let mut tx_meta = [PacketMetadata::EMPTY; 16];
        let mut tx_buffer = [0; 4096];

        let mut socket = UdpSocket::new(
            stack,
            &mut rx_meta,
            &mut rx_buffer,
            &mut tx_meta,
            &mut tx_buffer,
        );
        socket.bind(123).unwrap();

        let context = NtpContext::new(Timestamp::default());

        let ntp_addrs = stack
            .dns_query(NTP_SERVER, DnsQueryType::A)
            .await
            .expect("Failed to resolve DNS");
        if ntp_addrs.is_empty() {
            bail!("Failed to resolve DNS");
        }

        let mut counter = 0;
        loop {
            let addr: IpAddr = ntp_addrs[0].into();
            let result = get_time(SocketAddr::from((addr, 123)), &socket, context).await;

            match result {
                Ok(time) => {
                    info!("Time: {:?}", time);
                    return DateTime::from_timestamp(time.seconds as i64, 0)
                        .context("Could not convert Sntp result");
                }
                Err(e) => {
                    warn!("Error: {:?}", e);
                    counter += 1;
                    if counter > 10 {
                        bail!("Failed to get time from NTP server");
                    }
                    Timer::after(Duration::from_millis(100)).await;
                }
            }
        }
    }

    pub async fn flash_ota(&mut self) -> FatResult<()> {
        let capacity = self.ota_next.capacity();

        bail!("not implemented")
    }

    pub(crate) async fn wifi_scan(&mut self) -> FatResult<Vec<AccessPointInfo>> {
        info!("start wifi scan");
        let mut lock = self.controller.try_lock()?;
        info!("start wifi scan lock");
        let scan_config = ScanConfig {
            ssid: None,
            bssid: None,
            channel: None,
            show_hidden: false,
            scan_type: ScanTypeConfig::Active {
                min: Default::default(),
                max: Default::default(),
            },
        };
        let rv = lock.scan_with_config_async(scan_config).await?;
        info!("end wifi scan lock");
        Ok(rv)
    }

    pub(crate) fn last_pump_time(&self, plant: usize) -> Option<DateTime<Utc>> {
        let ts = unsafe { LAST_WATERING_TIMESTAMP }[plant];
        DateTime::from_timestamp_millis(ts)
    }
    pub(crate) fn store_last_pump_time(&mut self, plant: usize, time: DateTime<Utc>) {
        unsafe {
            LAST_WATERING_TIMESTAMP[plant] = time.timestamp_millis();
        }
    }
    pub(crate) fn set_low_voltage_in_cycle(&mut self) {
        unsafe {
            LOW_VOLTAGE_DETECTED = 1;
        }
    }
    pub(crate) fn clear_low_voltage_in_cycle(&mut self) {
        unsafe {
            LOW_VOLTAGE_DETECTED = 0;
        }
    }

    pub(crate) fn low_voltage_in_cycle(&mut self) -> bool {
        unsafe { LOW_VOLTAGE_DETECTED == 1 }
    }
    pub(crate) fn store_consecutive_pump_count(&mut self, plant: usize, count: u32) {
        unsafe {
            CONSECUTIVE_WATERING_PLANT[plant] = count;
        }
    }
    pub(crate) fn consecutive_pump_count(&mut self, plant: usize) -> u32 {
        unsafe { CONSECUTIVE_WATERING_PLANT[plant] }
    }
    pub(crate) fn get_restart_to_conf(&mut self) -> bool {
        unsafe { RESTART_TO_CONF == 1 }
    }
    pub(crate) fn set_restart_to_conf(&mut self, to_conf: bool) {
        unsafe {
            if to_conf {
                RESTART_TO_CONF = 1;
            } else {
                RESTART_TO_CONF = 0;
            }
        }
    }

    pub(crate) async fn wifi_ap(&mut self, fallback: bool) -> FatResult<Stack<'static>> {
        let ssid = match self.load_config().await {
            Ok(config) => config.network.ap_ssid.as_str().to_string(),
            Err(_) => "PlantCtrl Emergency Mode".to_string(),
        };

        let spawner = Spawner::for_current_executor().await;

        let device = self.interface_ap.take().unwrap();
        let gw_ip_addr_str = "192.168.71.1";
        let gw_ip_addr = Ipv4Addr::from_str(gw_ip_addr_str).expect("failed to parse gateway ip");

        let config = embassy_net::Config::ipv4_static(StaticConfigV4 {
            address: Ipv4Cidr::new(gw_ip_addr, 24),
            gateway: Some(gw_ip_addr),
            dns_servers: Default::default(),
        });

        let seed = (self.rng.random() as u64) << 32 | self.rng.random() as u64;

        println!("init secondary stack");
        // Init network stack
        let (stack, runner) = embassy_net::new(
            device,
            config,
            mk_static!(StackResources<4>, StackResources::<4>::new()),
            seed,
        );
        let stack = mk_static!(Stack, stack);

        let client_config = Configuration::AccessPoint(AccessPointConfiguration {
            ssid: ssid.clone(),
            ..Default::default()
        });

        self.controller
            .lock()
            .await
            .set_configuration(&client_config)?;

        println!("start new");
        self.controller.lock().await.start()?;
        println!("start net task");
        spawner.spawn(net_task(runner)).ok();
        println!("run dhcp");
        spawner.spawn(run_dhcp(stack.clone(), gw_ip_addr_str)).ok();

        loop {
            if stack.is_link_up() {
                break;
            }
            Timer::after(Duration::from_millis(500)).await;
        }
        while !stack.is_config_up() {
            Timer::after(Duration::from_millis(100)).await
        }
        println!("Connect to the AP `${ssid}` and point your browser to http://{gw_ip_addr_str}/");
        stack
            .config_v4()
            .inspect(|c| println!("ipv4 config: {c:?}"));

        Ok(stack.clone())
    }

    pub(crate) async fn wifi(
        &mut self,
        network_config: &NetworkConfig,
    ) -> FatResult<Stack<'static>> {
        esp_wifi::wifi_set_log_verbose();
        let ssid = network_config.ssid.clone();
        match &ssid {
            Some(ssid) => {
                if ssid.is_empty() {
                    bail!("Wifi ssid was empty")
                }
            }
            None => {
                bail!("Wifi ssid was empty")
            }
        }
        let ssid = ssid.unwrap().to_string();
        info!("attempting to connect wifi {ssid}");
        let password = match network_config.password {
            Some(ref password) => password.to_string(),
            None => "".to_string(),
        };
        let max_wait = network_config.max_wait;

        let spawner = Spawner::for_current_executor().await;

        let device = self.interface_sta.take().unwrap();
        let config = embassy_net::Config::dhcpv4(DhcpConfig::default());

        let seed = (self.rng.random() as u64) << 32 | self.rng.random() as u64;

        // Init network stack
        let (stack, runner) = embassy_net::new(
            device,
            config,
            mk_static!(StackResources<4>, StackResources::<4>::new()),
            seed,
        );
        let stack = mk_static!(Stack, stack);

        let client_config = Configuration::Client(ClientConfiguration {
            ssid,
            bssid: None,
            auth_method: AuthMethod::WPA2Personal, //FIXME read from config, fill via scan
            password,
            channel: None,
        });
        self.controller
            .lock()
            .await
            .set_configuration(&client_config)?;
        spawner.spawn(net_task(runner)).ok();
        self.controller.lock().await.start_async().await?;

        let timeout = {
            let guard = TIME_ACCESS.get().await.lock().await;
            guard.current_time_us()
        } + max_wait as u64 * 1000;
        loop {
            let state = esp_wifi::wifi::sta_state();
            match state {
                WifiState::StaStarted => {
                    self.controller.lock().await.connect()?;
                    break;
                }
                _ => {}
            }
            if {
                let guard = TIME_ACCESS.get().await.lock().await;
                guard.current_time_us()
            } > timeout
            {
                bail!("Timeout waiting for wifi sta ready")
            }
            Timer::after(Duration::from_millis(500)).await;
        }
        let timeout = {
            let guard = TIME_ACCESS.get().await.lock().await;
            guard.current_time_us()
        } + max_wait as u64 * 1000;
        loop {
            let state = esp_wifi::wifi::sta_state();
            match state {
                WifiState::StaConnected => {
                    break;
                }
                _ => {}
            }
            if {
                let guard = TIME_ACCESS.get().await.lock().await;
                guard.current_time_us()
            } > timeout
            {
                bail!("Timeout waiting for wifi sta connected")
            }
            Timer::after(Duration::from_millis(500)).await;
        }
        let timeout = {
            let guard = TIME_ACCESS.get().await.lock().await;
            guard.current_time_us()
        } + max_wait as u64 * 1000;
        while !stack.is_link_up() {
            if {
                let guard = TIME_ACCESS.get().await.lock().await;
                guard.current_time_us()
            } > timeout
            {
                bail!("Timeout waiting for wifi link up")
            }
            Timer::after(Duration::from_millis(500)).await;
        }
        let timeout = {
            let guard = TIME_ACCESS.get().await.lock().await;
            guard.current_time_us()
        } + max_wait as u64 * 1000;
        while !stack.is_config_up() {
            if {
                let guard = TIME_ACCESS.get().await.lock().await;
                guard.current_time_us()
            } > timeout
            {
                bail!("Timeout waiting for wifi config up")
            }
            Timer::after(Duration::from_millis(100)).await
        }
        Ok(stack.clone())
    }

    pub fn deep_sleep(
        &mut self,
        duration_in_ms: u64,
        mut rtc: MutexGuard<CriticalSectionRawMutex, Rtc>,
    ) -> ! {
        // Configure and enter deep sleep using esp-hal. Also keep prior behavior where
        // duration_in_ms == 0 triggers an immediate reset.

        // Mark the current OTA image as valid if we reached here while in pending verify.
        if let Ok(cur) = self.ota.current_ota_state() {
            if cur == OtaImageState::PendingVerify {
                self.ota
                    .set_current_ota_state(OtaImageState::Valid)
                    .expect("Could not set image to valid");
            }
        }

        if duration_in_ms == 0 {
            software_reset();
        } else {
            ///let timer = TimerWakeupSource::new(core::time::Duration::from_millis(duration_in_ms));
            let timer = TimerWakeupSource::new(core::time::Duration::from_millis(5000));
            let mut wake_pins: [(&mut dyn RtcPinWithResistors, WakeupLevel); 1] =
                [(&mut self.wake_gpio1, WakeupLevel::Low)];
            let ext1 = esp_hal::rtc_cntl::sleep::Ext1WakeupSource::new(&mut wake_pins);
            rtc.sleep_deep(&[&timer, &ext1]);
        }

        // We should never reach here because sleep_deep never returns, but just in case, reset.
        software_reset();
    }

    pub(crate) async fn load_config(&mut self) -> FatResult<PlantControllerConfig> {
        let cfg = PathBuf::try_from(CONFIG_FILE).unwrap();
        let data = self.fs.lock().await.read::<4096>(&cfg)?;
        let config: PlantControllerConfig = serde_json::from_slice(&data)?;
        return Ok(config);
    }
    pub(crate) async fn save_config(&mut self, config: Vec<u8>) -> FatResult<()> {
        let filesystem = self.fs.lock().await;
        let cfg = PathBuf::try_from(CONFIG_FILE)?;
        filesystem.write(&cfg, &*config)?;
        Ok(())
    }
    pub(crate) async fn list_files(&self) -> FatResult<FileList> {
        let path = PathBuf::new();

        let fs = self.fs.lock().await;
        let free_size = fs.available_space()?;
        let total_size = fs.total_space();

        let mut result = FileList {
            total: total_size,
            used: total_size - free_size,
            files: Vec::new(),
        };

        fs.read_dir_and_then(&path, |dir| {
            for entry in dir {
                let e = entry?;
                if e.file_type() == FileType::File {
                    result.files.push(FileInfo {
                        filename: e.path().to_string(),
                        size: e.metadata().len(),
                    });
                }
            }
            Ok(())
        })?;
        Ok(result)
    }

    pub(crate) async fn init_rtc_deepsleep_memory(
        &self,
        init_rtc_store: bool,
        to_config_mode: bool,
    ) {
        if init_rtc_store {
            unsafe {
                LAST_WATERING_TIMESTAMP = [0; PLANT_COUNT];
                CONSECUTIVE_WATERING_PLANT = [0; PLANT_COUNT];
                LOW_VOLTAGE_DETECTED = 0;
                if to_config_mode {
                    RESTART_TO_CONF = 1
                } else {
                    RESTART_TO_CONF = 0;
                }
            };
        } else {
            unsafe {
                if to_config_mode {
                    RESTART_TO_CONF = 1;
                }
                LOG_ACCESS
                    .lock()
                    .await
                    .log(
                        LogMessage::RestartToConfig,
                        RESTART_TO_CONF as u32,
                        0,
                        "",
                        "",
                    )
                    .await;
                LOG_ACCESS
                    .lock()
                    .await
                    .log(
                        LogMessage::LowVoltage,
                        LOW_VOLTAGE_DETECTED as u32,
                        0,
                        "",
                        "",
                    )
                    .await;
                for i in 0..PLANT_COUNT {
                    log::info!(
                        "LAST_WATERING_TIMESTAMP[{}] = UTC {}",
                        i,
                        LAST_WATERING_TIMESTAMP[i]
                    );
                }
                for i in 0..PLANT_COUNT {
                    log::info!(
                        "CONSECUTIVE_WATERING_PLANT[{}] = {}",
                        i,
                        CONSECUTIVE_WATERING_PLANT[i]
                    );
                }
            }
        }
    }

    pub(crate) async fn mqtt(&mut self, network_config: &NetworkConfig) -> FatResult<()> {
        let base_topic = network_config
            .base_topic
            .as_ref()
            .context("missing base topic")?;
        if base_topic.is_empty() {
            bail!("Mqtt base_topic was empty")
        }
        let _base_topic_copy = base_topic.clone();
        let mqtt_url = network_config
            .mqtt_url
            .as_ref()
            .context("missing mqtt url")?;
        if mqtt_url.is_empty() {
            bail!("Mqtt url was empty")
        }

        bail!("todo");
        //
        // let last_will_topic = format!("{}/state", base_topic);
        // let mqtt_client_config = MqttClientConfiguration {
        //     lwt: Some(LwtConfiguration {
        //         topic: &last_will_topic,
        //         payload: "lost".as_bytes(),
        //         qos: AtLeastOnce,
        //         retain: true,
        //     }),
        //     client_id: Some("plantctrl"),
        //     keep_alive_interval: Some(Duration::from_secs(60 * 60 * 2)),
        //     username: network_config.mqtt_user.as_ref().map(|v| &**v),
        //     password: network_config.mqtt_password.as_ref().map(|v| &**v),
        //     //room for improvement
        //     ..Default::default()
        // };
        //
        // let mqtt_connected_event_received = Arc::new(AtomicBool::new(false));
        // let mqtt_connected_event_ok = Arc::new(AtomicBool::new(false));
        //
        // let round_trip_ok = Arc::new(AtomicBool::new(false));
        // let round_trip_topic = format!("{}/internal/roundtrip", base_topic);
        // let stay_alive_topic = format!("{}/stay_alive", base_topic);
        // log(LogMessage::StayAlive, 0, 0, "", &stay_alive_topic);
        //
        // let mqtt_connected_event_received_copy = mqtt_connected_event_received.clone();
        // let mqtt_connected_event_ok_copy = mqtt_connected_event_ok.clone();
        // let stay_alive_topic_copy = stay_alive_topic.clone();
        // let round_trip_topic_copy = round_trip_topic.clone();
        // let round_trip_ok_copy = round_trip_ok.clone();
        // let client_id = mqtt_client_config.client_id.unwrap_or("not set");
        // log(LogMessage::MqttInfo, 0, 0, client_id, mqtt_url);
        // let mut client = EspMqttClient::new_cb(mqtt_url, &mqtt_client_config, move |event| {
        //     let payload = event.payload();
        //     match payload {
        //         embedded_svc::mqtt::client::EventPayload::Received {
        //             id: _,
        //             topic,
        //             data,
        //             details: _,
        //         } => {
        //             let data = String::from_utf8_lossy(data);
        //             if let Some(topic) = topic {
        //                 //todo use enums
        //                 if topic.eq(round_trip_topic_copy.as_str()) {
        //                     round_trip_ok_copy.store(true, std::sync::atomic::Ordering::Relaxed);
        //                 } else if topic.eq(stay_alive_topic_copy.as_str()) {
        //                     let value =
        //                         data.eq_ignore_ascii_case("true") || data.eq_ignore_ascii_case("1");
        //                     log(LogMessage::MqttStayAliveRec, 0, 0, &data, "");
        //                     STAY_ALIVE.store(value, std::sync::atomic::Ordering::Relaxed);
        //                 } else {
        //                     log(LogMessage::UnknownTopic, 0, 0, "", topic);
        //                 }
        //             }
        //         }
        //         esp_idf_svc::mqtt::client::EventPayload::Connected(_) => {
        //             mqtt_connected_event_received_copy
        //                 .store(true, std::sync::atomic::Ordering::Relaxed);
        //             mqtt_connected_event_ok_copy.store(true, std::sync::atomic::Ordering::Relaxed);
        //             log::info!("Mqtt connected");
        //         }
        //         esp_idf_svc::mqtt::client::EventPayload::Disconnected => {
        //             mqtt_connected_event_received_copy
        //                 .store(true, std::sync::atomic::Ordering::Relaxed);
        //             mqtt_connected_event_ok_copy.store(false, std::sync::atomic::Ordering::Relaxed);
        //             log::info!("Mqtt disconnected");
        //         }
        //         esp_idf_svc::mqtt::client::EventPayload::Error(esp_error) => {
        //             log::info!("EspMqttError reported {:?}", esp_error);
        //             mqtt_connected_event_received_copy
        //                 .store(true, std::sync::atomic::Ordering::Relaxed);
        //             mqtt_connected_event_ok_copy.store(false, std::sync::atomic::Ordering::Relaxed);
        //             log::info!("Mqtt error");
        //         }
        //         esp_idf_svc::mqtt::client::EventPayload::BeforeConnect => {
        //             log::info!("Mqtt before connect")
        //         }
        //         esp_idf_svc::mqtt::client::EventPayload::Subscribed(_) => {
        //             log::info!("Mqtt subscribed")
        //         }
        //         esp_idf_svc::mqtt::client::EventPayload::Unsubscribed(_) => {
        //             log::info!("Mqtt unsubscribed")
        //         }
        //         esp_idf_svc::mqtt::client::EventPayload::Published(_) => {
        //             log::info!("Mqtt published")
        //         }
        //         esp_idf_svc::mqtt::client::EventPayload::Deleted(_) => {
        //             log::info!("Mqtt deleted")
        //         }
        //     }
        // })?;
        //
        // let mut wait_for_connections_event = 0;
        // while wait_for_connections_event < 100 {
        //     wait_for_connections_event += 1;
        //     match mqtt_connected_event_received.load(std::sync::atomic::Ordering::Relaxed) {
        //         true => {
        //             log::info!("Mqtt connection callback received, progressing");
        //             match mqtt_connected_event_ok.load(std::sync::atomic::Ordering::Relaxed) {
        //                 true => {
        //                     log::info!(
        //                         "Mqtt did callback as connected, testing with roundtrip now"
        //                     );
        //                     //subscribe to roundtrip
        //                     client.subscribe(round_trip_topic.as_str(), ExactlyOnce)?;
        //                     client.subscribe(stay_alive_topic.as_str(), ExactlyOnce)?;
        //                     //publish to roundtrip
        //                     client.publish(
        //                         round_trip_topic.as_str(),
        //                         ExactlyOnce,
        //                         false,
        //                         "online_test".as_bytes(),
        //                     )?;
        //
        //                     let mut wait_for_roundtrip = 0;
        //                     while wait_for_roundtrip < 100 {
        //                         wait_for_roundtrip += 1;
        //                         match round_trip_ok.load(std::sync::atomic::Ordering::Relaxed) {
        //                             true => {
        //                                 log::info!("Round trip registered, proceeding");
        //                                 self.mqtt_client = Some(MqttClient {
        //                                     mqtt_client: client,
        //                                     base_topic: base_topic_copy,
        //                                 });
        //                                 return anyhow::Ok(());
        //                             }
        //                             false => {
        //                                 unsafe { vTaskDelay(10) };
        //                             }
        //                         }
        //                     }
        //                     bail!("Mqtt did not complete roundtrip in time");
        //                 }
        //                 false => {
        //                     bail!("Mqtt did respond but with failure")
        //                 }
        //             }
        //         }
        //         false => {
        //             unsafe { vTaskDelay(10) };
        //         }
        //     }
        // }
        // bail!("Mqtt did not fire connection callback in time");
    }
    pub(crate) async fn mqtt_publish(&mut self, _subtopic: &str, _message: &[u8]) -> FatResult<()> {
        bail!("todo");
        //
        // if self.mqtt_client.is_none() {
        //     return anyhow::Ok(());
        // }
        // if !subtopic.starts_with("/") {
        //     log::info!("Subtopic without / at start {}", subtopic);
        //     bail!("Subtopic without / at start {}", subtopic);
        // }
        // if subtopic.len() > 192 {
        //     log::info!("Subtopic exceeds 192 chars {}", subtopic);
        //     bail!("Subtopic exceeds 192 chars {}", subtopic);
        // }
        // let client = self.mqtt_client.as_mut().unwrap();
        // let mut full_topic: heapless::String<256> = heapless::String::new();
        // if full_topic.push_str(client.base_topic.as_str()).is_err() {
        //     log::info!("Some error assembling full_topic 1");
        //     bail!("Some error assembling full_topic 1")
        // };
        // if full_topic.push_str(subtopic).is_err() {
        //     log::info!("Some error assembling full_topic 2");
        //     bail!("Some error assembling full_topic 2")
        // };
        // let publish = client
        //     .mqtt_client
        //     .publish(&full_topic, ExactlyOnce, true, message);
        // Timer::after_millis(10).await;
        // match publish {
        //     OkStd(message_id) => {
        //         log::info!(
        //             "Published mqtt topic {} with message {:#?} msgid is {:?}",
        //             full_topic,
        //             String::from_utf8_lossy(message),
        //             message_id
        //         );
        //         anyhow::Ok(())
        //     }
        //     Err(err) => {
        //         log::info!(
        //             "Error during mqtt send on topic {} with message {:#?} error is {:?}",
        //             full_topic,
        //             String::from_utf8_lossy(message),
        //             err
        //         );
        //         Err(err)?
        //     }
        // }
    }
}

#[embassy_executor::task]
async fn run_dhcp(stack: Stack<'static>, gw_ip_addr: &'static str) {
    use core::net::{Ipv4Addr, SocketAddrV4};

    use edge_dhcp::{
        io::{self, DEFAULT_SERVER_PORT},
        server::{Server, ServerOptions},
    };
    use edge_nal::UdpBind;
    use edge_nal_embassy::{Udp, UdpBuffers};

    let ip = Ipv4Addr::from_str(gw_ip_addr).expect("dhcp task failed to parse gw ip");

    let mut buf = [0u8; 1500];

    let mut gw_buf = [Ipv4Addr::UNSPECIFIED];

    let buffers = UdpBuffers::<3, 1024, 1024, 10>::new();
    let unbound_socket = Udp::new(stack, &buffers);
    let mut bound_socket = unbound_socket
        .bind(core::net::SocketAddr::V4(SocketAddrV4::new(
            Ipv4Addr::UNSPECIFIED,
            DEFAULT_SERVER_PORT,
        )))
        .await
        .unwrap();

    loop {
        _ = io::server::run(
            &mut Server::<_, 64>::new_with_et(ip),
            &ServerOptions::new(ip, Some(&mut gw_buf)),
            &mut bound_socket,
            &mut buf,
        )
        .await
        .inspect_err(|e| log::warn!("DHCP server error: {e:?}"));
        Timer::after(Duration::from_millis(500)).await;
    }
}

#[embassy_executor::task(pool_size = 2)]
async fn net_task(mut runner: Runner<'static, WifiDevice<'static>>) {
    runner.run().await
}
