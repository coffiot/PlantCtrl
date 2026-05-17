use crate::bail;
use crate::config::{NetworkConfig, PlantControllerConfig};
use crate::hal::savegame_manager::SavegameManager;
use crate::hal::PLANT_COUNT;
use crate::log::{log, LogMessage};
use chrono::{DateTime, Utc};

use crate::fat_error::{ContextExt, FatError, FatResult};
use crate::hal::shared_flash::MutexFlashStorage;
use alloc::string::ToString;
use alloc::sync::Arc;
use alloc::{format, string::String, vec, vec::Vec};
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::sync::atomic::Ordering;
use embassy_executor::Spawner;
use embassy_net::dns::DnsQueryType;
use embassy_net::udp::{PacketMetadata, UdpSocket};
use embassy_net::{DhcpConfig, IpAddress, Ipv4Cidr, Runner, Stack, StackResources, StaticConfigV4};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_sync::once_lock::OnceLock;
use embassy_time::{Duration, Timer, WithTimeout};
use embedded_storage::nor_flash::{check_erase, NorFlash, ReadNorFlash, RmwNorFlashStorage};
use esp_bootloader_esp_idf::ota::OtaImageState::Valid;
use esp_bootloader_esp_idf::ota::{Ota, OtaImageState};
use esp_bootloader_esp_idf::partitions::{AppPartitionSubType, FlashRegion};
use esp_hal::gpio::{Input, RtcPinWithResistors};
use esp_hal::rng::Rng;
use esp_hal::rtc_cntl::{
    sleep::{TimerWakeupSource, WakeupLevel},
    Rtc,
};
use esp_hal::system::software_reset;
use esp_hal::uart::Uart;
use esp_hal::Blocking;
use esp_println::println;
use esp_radio::wifi::ap::{AccessPointConfig, AccessPointInfo};
use esp_radio::wifi::scan::{ScanConfig, ScanTypeConfig};
use esp_radio::wifi::sta::StationConfig;
use esp_radio::wifi::{AuthenticationMethod, Config, Interface, WifiController};
use log::{error, info, warn};
use portable_atomic::AtomicBool;
use sntpc::{get_time, NtpContext, NtpTimestampGenerator, NtpUdpSocket};

#[esp_hal::ram(unstable(rtc_fast), unstable(persistent))]
static mut LAST_WATERING_TIMESTAMP: [i64; PLANT_COUNT] = [0; PLANT_COUNT];
#[esp_hal::ram(unstable(rtc_fast), unstable(persistent))]
static mut CONSECUTIVE_WATERING_PLANT: [u32; PLANT_COUNT] = [0; PLANT_COUNT];
#[esp_hal::ram(unstable(rtc_fast), unstable(persistent))]
static mut LAST_FERTILIZER_TIMESTAMP: [i64; PLANT_COUNT] = [0; PLANT_COUNT];
#[esp_hal::ram(unstable(rtc_fast), unstable(persistent))]
static mut LOW_VOLTAGE_DETECTED: i8 = 0;
#[esp_hal::ram(unstable(rtc_fast), unstable(persistent))]
static mut RESTART_TO_CONF: i8 = 0;
#[esp_hal::ram(unstable(rtc_fast), unstable(persistent))]
static mut LAST_CORROSION_PROTECTION_CHECK_DAY: i8 = -1;

const NTP_SERVER: &str = "pool.ntp.org";

#[derive(Copy, Clone, Default)]
struct Timestamp {
    stamp: DateTime<Utc>,
}

struct EmbassyNtpSocket<'a, 'b> {
    socket: &'a UdpSocket<'b>,
}

impl<'a, 'b> EmbassyNtpSocket<'a, 'b> {
    fn new(socket: &'a UdpSocket<'b>) -> Self {
        Self { socket }
    }
}

impl NtpUdpSocket for EmbassyNtpSocket<'_, '_> {
    async fn send_to(&self, buf: &[u8], addr: SocketAddr) -> sntpc::Result<usize> {
        self.socket
            .send_to(buf, addr)
            .await
            .map_err(|_| sntpc::Error::Network)?;
        Ok(buf.len())
    }

    async fn recv_from(&self, buf: &mut [u8]) -> sntpc::Result<(usize, SocketAddr)> {
        let (len, metadata) = self
            .socket
            .recv_from(buf)
            .await
            .map_err(|_| sntpc::Error::Network)?;
        let addr = match metadata.endpoint.addr {
            IpAddress::Ipv4(ip) => IpAddr::V4(ip),
            IpAddress::Ipv6(ip) => IpAddr::V6(ip),
        };
        Ok((len, SocketAddr::new(addr, metadata.endpoint.port)))
    }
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
    pub savegame: SavegameManager,
    pub rng: Rng,
    //first starter (ap or sta will take these)
    pub interface_sta: Option<Interface<'static>>,
    pub interface_ap: Option<Interface<'static>>,
    pub controller: Arc<Mutex<CriticalSectionRawMutex, WifiController<'static>>>,

    pub boot_button: Input<'a>,

    // RTC-capable GPIO used as external wake source (store the raw peripheral)
    pub wake_gpio1: esp_hal::peripherals::GPIO1<'static>,
    pub uart0: Uart<'a, Blocking>,

    pub rtc: Rtc<'a>,

    pub ota: Ota<'static, RmwNorFlashStorage<'static, &'static mut MutexFlashStorage>>,
    pub ota_target: &'static mut FlashRegion<'static, MutexFlashStorage>,
    pub current: AppPartitionSubType,
    pub slot0_state: OtaImageState,
    pub slot1_state: OtaImageState,
}

// SAFETY: On this target we never move Esp across OS threads; the firmware runs single-core
// cooperative tasks with Embassy. All interior mutability of non-Send peripherals is gated
// behind &mut self or embassy_sync Mutex with CriticalSectionRawMutex, which does not rely on
// thread scheduling. Therefore it is sound to mark Esp as Send to satisfy trait object bounds
// (e.g., Box<dyn BoardInteraction + Send>). If you add fields that are accessed from multiple
// CPU cores/threads, reconsider this.
unsafe impl Send for Esp<'_> {}

macro_rules! mk_static {
    ($t:ty,$val:expr) => {{
        static STATIC_CELL: static_cell::StaticCell<$t> = static_cell::StaticCell::new();
        #[deny(unused_attributes)]
        let x = STATIC_CELL.uninit().write($val);
        x
    }};
}

impl Esp<'_> {
    pub fn get_time(&self) -> DateTime<Utc> {
        DateTime::from_timestamp_micros(self.rtc.current_time_us() as i64)
            .unwrap_or(DateTime::UNIX_EPOCH)
    }

    pub fn set_time(&mut self, time: DateTime<Utc>) {
        self.rtc.set_current_time_us(time.timestamp_micros() as u64);
    }

    pub(crate) async fn read_serial_line(&mut self) -> FatResult<Option<alloc::string::String>> {
        let mut buf = [0u8; 1];
        let mut line = String::new();
        loop {
            match self.uart0.read_buffered(&mut buf) {
                Ok(read) => {
                    if read == 0 {
                        return Ok(None);
                    }
                    let c = buf[0] as char;
                    if c == '\n' {
                        return Ok(Some(line));
                    }
                    line.push(c);
                }
                Err(error) => {
                    if line.is_empty() {
                        return Ok(None);
                    } else {
                        error!("Error reading serial line: {error:?}");
                        // If we already have some data, we should probably wait a bit or just return what we have?
                        // But the protocol expects a full line or message.
                        // For simplicity in config mode, we can block here or just return None if nothing is there yet.
                        // However, if we started receiving, we should probably finish or timeout.
                        continue;
                    }
                }
            }
        }
    }

    pub(crate) async fn write_ota(&mut self, offset: u32, buf: &[u8]) -> Result<(), FatError> {
        let _ = check_erase(self.ota_target, offset, offset + 4096);
        info!("erasing and writing block 0x{offset:x}");
        self.ota_target.erase(offset, offset + 4096)?;

        let mut temp = vec![0; buf.len()];
        let read_back = temp.as_mut_slice();
        //change to nor flash, align writes!
        self.ota_target.write(offset, buf)?;
        self.ota_target.read(offset, read_back)?;
        if buf != read_back {
            info!("Expected {buf:?} but got {read_back:?}");
            bail!(
                "Flash error, read back does not match write buffer at offset {:x}",
                offset
            )
        }
        Ok(())
    }

    pub(crate) async fn finalize_ota(&mut self) -> Result<(), FatError> {
        let current = self.ota.current_app_partition()?;
        if self.ota.current_ota_state()? != Valid {
            info!("Validating current slot {current:?} as it was able to ota");
            self.ota.set_current_ota_state(Valid)?;
        }
        let next = match current {
            AppPartitionSubType::Ota0 => AppPartitionSubType::Ota1,
            AppPartitionSubType::Ota1 => AppPartitionSubType::Ota0,
            _ => {
                bail!("Invalid current slot {current:?} for ota");
            }
        };
        self.ota.set_current_app_partition(next)?;
        info!("switched slot");
        self.ota.set_current_ota_state(OtaImageState::New)?;
        info!("switched state for new partition");
        let state_new = self.ota.current_ota_state()?;
        info!("state on new partition now {state_new:?}");
        self.set_restart_to_conf(true);
        Ok(())
    }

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
        socket.bind(123).context("Could not bind UDP socket")?;

        let context = NtpContext::new(Timestamp::default());
        let ntp_socket = EmbassyNtpSocket::new(&socket);

        let ntp_addrs = stack
            .dns_query(NTP_SERVER, DnsQueryType::A)
            .await
            .context("Failed to resolve DNS")?;

        if ntp_addrs.is_empty() {
            bail!("No IP addresses found for NTP server");
        }
        let ntp = ntp_addrs[0];
        info!("NTP server: {ntp:?}");

        let mut counter = 0;
        loop {
            let addr: IpAddr = ntp.into();
            let timeout = get_time(SocketAddr::from((addr, 123)), &ntp_socket, context)
                .with_timeout(Duration::from_millis((_max_wait_ms / 10) as u64))
                .await;

            match timeout {
                Ok(result) => {
                    let time = result?;
                    info!("Time: {time:?}");
                    return DateTime::from_timestamp(time.seconds as i64, 0)
                        .context("Could not convert Sntp result");
                }
                Err(err) => {
                    warn!("sntp timeout, retry: {err:?}");
                    counter += 1;
                    if counter > 10 {
                        bail!("Failed to get time from NTP server");
                    }
                    Timer::after(Duration::from_millis(100)).await;
                }
            }
        }
    }

    pub(crate) async fn wifi_scan(&mut self) -> FatResult<Vec<AccessPointInfo>> {
        info!("start wifi scan");
        let mut lock = self.controller.try_lock()?;
        info!("start wifi scan lock");
        let scan_config = ScanConfig::default().with_scan_type(ScanTypeConfig::Active {
            min: esp_hal::time::Duration::from_millis(0),
            max: esp_hal::time::Duration::from_millis(0),
        });
        let rv = lock.scan_async(&scan_config).await?;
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
    pub(crate) fn last_fertilizer_time(&self, plant: usize) -> i64 {
        unsafe { LAST_FERTILIZER_TIMESTAMP[plant] }
    }
    pub(crate) fn store_last_fertilizer_time(&mut self, plant: usize, time: DateTime<Utc>) {
        unsafe {
            LAST_FERTILIZER_TIMESTAMP[plant] = time.timestamp_millis();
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
    pub(crate) fn get_last_corrosion_protection_check_day(&self) -> i8 {
        unsafe { LAST_CORROSION_PROTECTION_CHECK_DAY }
    }
    pub(crate) fn set_last_corrosion_protection_check_day(&mut self, day: i8) {
        unsafe {
            LAST_CORROSION_PROTECTION_CHECK_DAY = day;
        }
    }

    pub(crate) async fn wifi_ap(&mut self, spawner: Spawner) -> FatResult<Stack<'static>> {
        let ssid = match self.load_config().await {
            Ok(config) => config.network.ap_ssid.as_str().to_string(),
            Err(_) => "PlantCtrl Emergency Mode".to_string(),
        };

        let device = self
            .interface_ap
            .take()
            .context("AP interface already taken")?;
        let gw_ip_addr = Ipv4Addr::new(192, 168, 71, 1);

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

        let client_config =
            Config::AccessPoint(AccessPointConfig::default().with_ssid(ssid.clone()));
        self.controller.lock().await.set_config(&client_config)?;

        println!("start net task");
        spawner.spawn(net_task(runner)?);
        println!("run dhcp");
        spawner.spawn(run_dhcp(*stack, gw_ip_addr)?);

        loop {
            if stack.is_link_up() {
                break;
            }
            Timer::after(Duration::from_millis(500)).await;
        }
        while !stack.is_config_up() {
            Timer::after(Duration::from_millis(100)).await
        }
        println!("Connect to the AP `${ssid}` and point your browser to http://{gw_ip_addr}/");
        stack
            .config_v4()
            .inspect(|c| println!("ipv4 config: {c:?}"));

        Ok(*stack)
    }

    pub(crate) async fn wifi(
        &mut self,
        network_config: &NetworkConfig,
        spawner: Spawner,
    ) -> FatResult<Stack<'static>> {
        esp_radio::wifi_set_log_verbose();
        let ssid = match &network_config.ssid {
            Some(ssid) => {
                if ssid.is_empty() {
                    bail!("Wifi ssid was empty")
                }
                ssid.to_string()
            }
            None => {
                bail!("Wifi ssid was empty")
            }
        };
        info!("attempting to connect wifi {ssid}");
        let password = match network_config.password {
            Some(ref password) => password.to_string(),
            None => "".to_string(),
        };
        let max_wait = network_config.max_wait;

        let device = self
            .interface_sta
            .take()
            .context("STA interface already taken")?;
        let config = embassy_net::Config::dhcpv4(DhcpConfig::default());

        let seed = (self.rng.random() as u64) << 32 | self.rng.random() as u64;

        // Init network stack
        let (stack, runner) = embassy_net::new(
            device,
            config,
            mk_static!(StackResources<8>, StackResources::<8>::new()),
            seed,
        );
        let stack = mk_static!(Stack, stack);

        let auth_method = if password.is_empty() {
            AuthenticationMethod::None
        } else {
            AuthenticationMethod::Wpa2Personal
        };
        let client_config = StationConfig::default()
            .with_ssid(ssid)
            .with_auth_method(auth_method)
            .with_password(password);

        self.controller
            .lock()
            .await
            .set_config(&Config::Station(client_config))?;
        spawner.spawn(net_task(runner)?);
        self.controller
            .lock()
            .await
            .connect_async()
            .with_timeout(Duration::from_millis(max_wait as u64 * 1000))
            .await
            .context("Timeout waiting for wifi sta connected")??;

        let res = async {
            while !stack.is_link_up() {
                Timer::after(Duration::from_millis(500)).await;
            }
            Ok::<(), FatError>(())
        }
        .with_timeout(Duration::from_millis(max_wait as u64 * 1000))
        .await;

        if res.is_err() {
            bail!("Timeout waiting for wifi link up")
        }

        let res = async {
            while !stack.is_config_up() {
                Timer::after(Duration::from_millis(100)).await
            }
            Ok::<(), FatError>(())
        }
        .with_timeout(Duration::from_millis(max_wait as u64 * 1000))
        .await;

        if res.is_err() {
            bail!("Timeout waiting for wifi config up")
        }

        info!("Connected WIFI, dhcp: {:?}", stack.config_v4());
        Ok(*stack)
    }

    pub fn deep_sleep(&mut self, duration_in_ms: u64) -> ! {
        // Mark the current OTA image as valid if we reached here while in pending verify.
        if let Ok(cur) = self.ota.current_ota_state() {
            if cur == OtaImageState::PendingVerify {
                info!("Marking OTA image as valid");
                if let Err(err) = self.ota.set_current_ota_state(Valid) {
                    error!("Could not set image to valid: {:?}", err);
                }
            }
        } else {
            info!("No OTA image to mark as valid");
        }

        if duration_in_ms == 0 {
            software_reset();
        } else {
            let timer = TimerWakeupSource::new(core::time::Duration::from_millis(duration_in_ms));
            let mut wake_pins: [(&mut dyn RtcPinWithResistors, WakeupLevel); 1] =
                [(&mut self.wake_gpio1, WakeupLevel::Low)];
            let ext1 = esp_hal::rtc_cntl::sleep::Ext1WakeupSource::new(&mut wake_pins);
            self.rtc.sleep_deep(&[&timer, &ext1]);
        }
    }

    /// Load the most recently saved config from flash.
    pub(crate) async fn load_config(&mut self) -> FatResult<PlantControllerConfig> {
        match self.savegame.load_latest()? {
            None => bail!("No config stored"),
            Some(data) => {
                let config: PlantControllerConfig = serde_json::from_slice(&data)?;
                Ok(config)
            }
        }
    }

    /// Load a config from a specific save slot.
    pub(crate) async fn load_config_slot(&mut self, idx: usize) -> FatResult<String> {
        match self.savegame.load_slot(idx)? {
            None => bail!("Slot {idx} is empty or invalid"),
            Some(data) => Ok(String::from_utf8_lossy(&data).to_string()),
        }
    }

    /// Persist a JSON config blob to the next wear-leveling slot.
    /// Retries once on flash error.
    pub(crate) async fn save_config(&mut self, config: Vec<u8>) -> FatResult<()> {
        let timestamp = self.get_time().to_rfc3339();
        self.savegame.save(config.as_slice(), &timestamp)?;

        match self.savegame.load_latest()? {
            None => bail!("Config save verification failed: no latest save found"),
            Some(data) => {
                let _: PlantControllerConfig = serde_json::from_slice(&data)?;
                Ok(())
            }
        }
    }

    /// Delete a specific save slot by erasing it on flash.
    pub(crate) async fn delete_save_slot(&mut self, idx: usize) -> FatResult<()> {
        self.savegame.delete_slot(idx)
    }

    /// Return metadata about all valid save slots.
    pub(crate) async fn list_saves(
        &mut self,
    ) -> FatResult<alloc::vec::Vec<crate::hal::savegame_manager::SaveInfo>> {
        self.savegame.list_saves()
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
                LAST_CORROSION_PROTECTION_CHECK_DAY = -1;
            };
        } else {
            unsafe {
                if to_config_mode {
                    RESTART_TO_CONF = 1;
                }
                log(
                    LogMessage::RestartToConfig,
                    RESTART_TO_CONF as u32,
                    0,
                    "",
                    "",
                );
                log(
                    LogMessage::LowVoltage,
                    LOW_VOLTAGE_DETECTED as u32,
                    0,
                    "",
                    "",
                );
                // is executed before main, no other code will alter these values during printing
                #[allow(static_mut_refs)]
                for (i, time) in LAST_WATERING_TIMESTAMP.iter().enumerate() {
                    info!("LAST_WATERING_TIMESTAMP[{i}] = UTC {time}");
                }
                // is executed before main, no other code will alter these values during printing
                #[allow(static_mut_refs)]
                for (i, item) in CONSECUTIVE_WATERING_PLANT.iter().enumerate() {
                    info!("CONSECUTIVE_WATERING_PLANT[{i}] = {item}");
                }
            }
        }
    }

}

#[embassy_executor::task(pool_size = 2)]
async fn net_task(mut runner: Runner<'static, Interface<'static>>) {
    runner.run().await;
}

#[embassy_executor::task]
async fn run_dhcp(stack: Stack<'static>, ip: Ipv4Addr) {
    use core::net::SocketAddrV4;

    use edge_dhcp::{
        io::{self, DEFAULT_SERVER_PORT},
        server::{Server, ServerOptions},
    };
    use edge_nal::UdpBind;
    use edge_nal_embassy::{Udp, UdpBuffers};

    let mut buf = [0u8; 1500];

    let mut gw_buf = [Ipv4Addr::UNSPECIFIED];

    let buffers = UdpBuffers::<3, 1024, 1024, 10>::new();
    let unbound_socket = Udp::new(stack, &buffers);
    let mut bound_socket = match unbound_socket
        .bind(SocketAddr::V4(SocketAddrV4::new(
            Ipv4Addr::UNSPECIFIED,
            DEFAULT_SERVER_PORT,
        )))
        .await
    {
        Ok(s) => s,
        Err(e) => {
            error!("dhcp task failed to bind socket: {:?}", e);
            return;
        }
    };

    loop {
        _ = io::server::run(
            &mut Server::<_, 64>::new_with_et(ip),
            &ServerOptions::new(ip, Some(&mut gw_buf)),
            &mut bound_socket,
            &mut buf,
        )
        .await
        .inspect_err(|e| warn!("DHCP server error: {e:?}"));
        Timer::after(Duration::from_millis(500)).await;
    }
}
