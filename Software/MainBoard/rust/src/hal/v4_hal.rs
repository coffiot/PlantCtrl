use crate::bail;
use crate::config::PlantControllerConfig;
use crate::fat_error::{ContextExt, FatError, FatResult};
use crate::hal::battery::BatteryInteraction;
use crate::hal::esp::{hold_disable, hold_enable, Esp};
use crate::hal::rtc::{BackupHeader, RTCModuleInteraction, EEPROM_PAGE, X25};
use crate::hal::water::TankSensor;
use crate::hal::{
    BoardInteraction, Detection, DetectionRequest, FreePeripherals, Moistures, Sensor, I2C_DRIVER,
    PLANT_COUNT,
};
use crate::log::{log, LogMessage};
use alloc::boxed::Box;
use alloc::string::ToString;
use async_trait::async_trait;
use canapi::id::{classify, plant_id, MessageKind, IDENTIFY_CMD_OFFSET};
use canapi::SensorSlot;
use chrono::{DateTime, FixedOffset, Utc};
use core::cmp::min;
use embassy_embedded_hal::shared_bus::blocking::i2c::I2cDevice;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_time::{Duration, Timer, WithTimeout};
use embedded_can::{Frame, Id};
use esp_hal::gpio::{Flex, Input, InputConfig, Level, Output, OutputConfig, Pull};
use esp_hal::i2c::master::I2c;
use esp_hal::twai::{EspTwaiError, EspTwaiFrame, StandardId, Twai, TwaiConfiguration, TwaiMode};
use esp_hal::{twai, Async, Blocking};
use ina219::address::{Address, Pin};
use ina219::calibration::UnCalibrated;
use ina219::configuration::{Configuration, OperatingMode, Resolution};
use ina219::SyncIna219;
use log::{error, info, warn};
use measurements::Resistance;
use measurements::{Current, Voltage};
// use no_panic::no_panic;
use pca9535::{GPIOBank, Pca9535Immediate, StandardExpanderInterface};

pub const BACKUP_HEADER_MAX_SIZE: usize = 64;

const MPPT_CURRENT_SHUNT_OHMS: f64 = 0.05_f64;
const TWAI_BAUDRATE: twai::BaudRate = twai::BaudRate::Custom(twai::TimingConfig {
    baud_rate_prescaler: 200, // 40MHz / 200 * 2 = 100 on C6, 100 * 20 = 2000 divisor, 40MHz / 2000 = 20kHz
    sync_jump_width: 3,       // 4 TQ
    tseg_1: 15,
    tseg_2: 4,
    triple_sample: true,
});

pub enum Charger<'a> {
    SolarMpptV1 {
        mppt_ina: SyncIna219<
            I2cDevice<'a, CriticalSectionRawMutex, I2c<'static, Blocking>>,
            UnCalibrated,
        >,
        solar_is_day: Input<'a>,
        charge_indicator: Output<'a>,
    },
    ErrorInit {},
}

impl<'a> Charger<'a> {
    pub(crate) fn get_mppt_current(&mut self) -> FatResult<Current> {
        match self {
            Charger::SolarMpptV1 { mppt_ina, .. } => {
                let v = mppt_ina.shunt_voltage()?;
                let shunt_voltage = Voltage::from_microvolts(v.shunt_voltage_uv().abs() as f64);
                let shut_value = Resistance::from_ohms(MPPT_CURRENT_SHUNT_OHMS);
                let current = shunt_voltage.as_volts() / shut_value.as_ohms();
                Ok(Current::from_amperes(current))
            }
            Charger::ErrorInit { .. } => {
                bail!("hardware error during init");
            }
        }
    }

    pub(crate) fn get_mptt_voltage(&mut self) -> FatResult<Voltage> {
        match self {
            Charger::SolarMpptV1 { mppt_ina, .. } => {
                let v = mppt_ina.bus_voltage()?;
                Ok(Voltage::from_millivolts(v.voltage_mv() as f64))
            }
            Charger::ErrorInit { .. } => {
                bail!("hardware error during init");
            }
        }
    }
}

impl Charger<'_> {
    pub(crate) fn power_save(&mut self) {
        if let Charger::SolarMpptV1 { mppt_ina, .. } = self {
            let _ = mppt_ina
                .set_configuration(Configuration {
                    reset: Default::default(),
                    bus_voltage_range: Default::default(),
                    shunt_voltage_range: Default::default(),
                    bus_resolution: Default::default(),
                    shunt_resolution: Default::default(),
                    operating_mode: OperatingMode::PowerDown,
                })
                .map_err(|e| {
                    info!(
                        "Error setting ina mppt configuration during deep sleep preparation{e:?}"
                    );
                });
        }
    }
    fn set_charge_indicator(&mut self, charging: bool) -> FatResult<()> {
        if let Self::SolarMpptV1 {
            charge_indicator, ..
        } = self
        {
            charge_indicator.set_level(charging.into());
        }
        Ok(())
    }

    fn is_day(&self) -> bool {
        match self {
            Charger::SolarMpptV1 { solar_is_day, .. } => solar_is_day.is_high(),
            _ => true,
        }
    }
}

pub struct V4<'a> {
    esp: Esp<'a>,
    tank_sensor: TankSensor<'a>,
    charger: Charger<'a>,
    rtc_module: Box<dyn RTCModuleInteraction + Send>,
    battery_monitor: Box<dyn BatteryInteraction + Send>,
    config: PlantControllerConfig,

    awake: Output<'a>,
    light: Output<'a>,
    general_fault: Output<'a>,
    pump_expander: Pca9535Immediate<I2cDevice<'a, CriticalSectionRawMutex, I2c<'static, Blocking>>>,
    pump_ina: Option<
        SyncIna219<I2cDevice<'a, CriticalSectionRawMutex, I2c<'static, Blocking>>, UnCalibrated>,
    >,
    can_power: Output<'static>,

    extra1: Output<'a>,
    extra2: Output<'a>,
    twai_config: Option<TwaiConfiguration<'static, Blocking>>,

    /// Last known firmware build timestamps per sensor (minutes since Unix epoch).
    /// Updated during detect_sensors; preserved across normal measurement cycles.
    sensor_a_build_minutes: [Option<u32>; PLANT_COUNT],
    sensor_b_build_minutes: [Option<u32>; PLANT_COUNT],
}

pub(crate) async fn create_v4(
    peripherals: FreePeripherals<'static>,
    esp: Esp<'static>,
    config: PlantControllerConfig,
    battery_monitor: Box<dyn BatteryInteraction + Send>,
    rtc_module: Box<dyn RTCModuleInteraction + Send>,
) -> Result<Box<dyn BoardInteraction<'static> + Send + 'static>, FatError> {
    info!("Start v4");
    let mut awake = Output::new(peripherals.gpio21, Level::High, OutputConfig::default());
    awake.set_high();
    info!("v4: gpio21 awake ok");

    let mut general_fault = Output::new(peripherals.gpio23, Level::Low, OutputConfig::default());
    general_fault.set_low();
    info!("v4: gpio23 general_fault ok");

    let twai_config = Some(TwaiConfiguration::new(
        peripherals.twai,
        peripherals.gpio0,
        peripherals.gpio2,
        TWAI_BAUDRATE,
        TwaiMode::Normal,
    ));
    info!("v4: twai config ok");

    let extra1 = Output::new(peripherals.gpio6, Level::Low, OutputConfig::default());
    info!("v4: gpio6 extra1 ok");
    let extra2 = Output::new(peripherals.gpio15, Level::Low, OutputConfig::default());
    info!("v4: gpio15 extra2 ok");

    let one_wire_pin = Flex::new(peripherals.gpio18);
    info!("v4: gpio18 one_wire ok");
    let tank_power_pin = Output::new(peripherals.gpio11, Level::Low, OutputConfig::default());
    info!("v4: gpio11 tank_power ok");
    let flow_sensor_pin = Input::new(
        peripherals.gpio4,
        InputConfig::default().with_pull(Pull::Up),
    );
    info!("v4: gpio4 flow_sensor ok");

    info!("v4: creating tank sensor");
    let tank_sensor = TankSensor::create(
        one_wire_pin,
        peripherals.adc1,
        peripherals.gpio5,
        tank_power_pin,
        flow_sensor_pin,
        peripherals.pcnt1,
    )?;
    info!("v4: tank sensor ok");

    let can_power = Output::new(peripherals.gpio22, Level::Low, OutputConfig::default());
    info!("v4: gpio22 can_power ok");

    let solar_is_day = Input::new(peripherals.gpio7, InputConfig::default());
    info!("v4: gpio7 solar_is_day ok");
    let light = Output::new(peripherals.gpio10, Level::Low, Default::default());
    info!("v4: gpio10 light ok");
    let charge_indicator = Output::new(peripherals.gpio3, Level::Low, Default::default());
    info!("v4: gpio3 charge_indicator ok");

    info!("Start pump expander");
    let pump_device = I2cDevice::new(I2C_DRIVER.get().await);
    let mut pump_expander = Pca9535Immediate::new(pump_device, 32);
    for pin in 0..8 {
        let _ = pump_expander.pin_set_low(GPIOBank::Bank0, pin);
        let _ = pump_expander.pin_set_low(GPIOBank::Bank1, pin);
        let _ = pump_expander.pin_into_output(GPIOBank::Bank0, pin);
        let _ = pump_expander.pin_into_output(GPIOBank::Bank1, pin);
        let _ = pump_expander.pin_set_low(GPIOBank::Bank0, pin);
        let _ = pump_expander.pin_set_low(GPIOBank::Bank1, pin);
    }

    info!("Start mppt");
    let mppt_current = I2cDevice::new(I2C_DRIVER.get().await);
    let mppt_ina = match SyncIna219::new(mppt_current, Address::from_pins(Pin::Vcc, Pin::Gnd)) {
        Ok(mut ina) => {
            // Prefer higher averaging for more stable readings
            let _ = ina.set_configuration(Configuration {
                reset: Default::default(),
                bus_voltage_range: Default::default(),
                shunt_voltage_range: Default::default(),
                bus_resolution: Default::default(),
                shunt_resolution: Resolution::Avg128,
                operating_mode: Default::default(),
            });
            Some(ina)
        }
        Err(err) => {
            info!("Error creating mppt ina: {err:?}");
            None
        }
    };

    info!("Start pump current sensor");
    let pump_current_dev = I2cDevice::new(I2C_DRIVER.get().await);
    let pump_ina = match SyncIna219::new(pump_current_dev, Address::from_pins(Pin::Gnd, Pin::Sda)) {
        Ok(ina) => Some(ina),
        Err(err) => {
            info!("Error creating pump ina: {err:?}");
            None
        }
    };

    let charger = match mppt_ina {
        Some(mut mppt_ina) => {
            mppt_ina.set_configuration(Configuration {
                reset: Default::default(),
                bus_voltage_range: Default::default(),
                shunt_voltage_range: Default::default(),
                bus_resolution: Default::default(),
                shunt_resolution: Resolution::Avg128,
                operating_mode: Default::default(),
            })?;

            Charger::SolarMpptV1 {
                mppt_ina,
                solar_is_day,
                charge_indicator,
            }
        }
        None => Charger::ErrorInit {},
    };

    info!("Assembling final v4 board interaction object");
    let v = V4 {
        rtc_module,
        esp,
        awake,
        tank_sensor,
        light,
        general_fault,
        pump_expander,
        config,
        battery_monitor,
        pump_ina,
        charger,
        extra1,
        extra2,
        can_power,
        twai_config,
        sensor_a_build_minutes: [None; PLANT_COUNT],
        sensor_b_build_minutes: [None; PLANT_COUNT],
    };
    Ok(Box::new(v))
}

#[async_trait(?Send)]
impl<'a> BoardInteraction<'a> for V4<'a> {
    fn get_tank_sensor(&mut self) -> Result<&mut TankSensor<'a>, FatError> {
        Ok(&mut self.tank_sensor)
    }

    fn get_esp(&mut self) -> &mut Esp<'a> {
        &mut self.esp
    }

    fn get_config(&mut self) -> &PlantControllerConfig {
        &self.config
    }

    fn get_battery_monitor(&mut self) -> &mut Box<dyn BatteryInteraction + Send> {
        &mut self.battery_monitor
    }

    fn get_rtc_module(&mut self) -> &mut Box<dyn RTCModuleInteraction + Send> {
        &mut self.rtc_module
    }

    async fn get_time(&mut self) -> DateTime<Utc> {
        self.esp.get_time()
    }

    async fn set_time(&mut self, time: &DateTime<FixedOffset>) -> FatResult<()> {
        self.rtc_module.set_rtc_time(&time.to_utc()).await?;
        self.esp.set_time(time.to_utc());
        Ok(())
    }

    async fn set_charge_indicator(&mut self, charging: bool) -> Result<(), FatError> {
        self.charger.set_charge_indicator(charging)
    }

    async fn deep_sleep_ms(&mut self, duration_in_ms: u64) -> ! {
        self.awake.set_low();
        self.charger.power_save();
        self.esp.deep_sleep(duration_in_ms);
    }

    fn is_day(&self) -> bool {
        self.charger.is_day()
    }

    async fn light(&mut self, enable: bool) -> Result<(), FatError> {
        hold_disable(10);
        self.light.set_level(enable.into());
        hold_enable(10);
        Ok(())
    }

    async fn pump(&mut self, plant: usize, enable: bool) -> FatResult<()> {
        if enable {
            self.pump_expander
                .pin_set_high(GPIOBank::Bank0, plant as u8)?;
        } else {
            self.pump_expander
                .pin_set_low(GPIOBank::Bank0, plant as u8)?;
        }
        Ok(())
    }

    async fn pump_current(&mut self, _plant: usize) -> Result<Current, FatError> {
        // sensor is shared for all pumps, ignore plant id
        match self.pump_ina.as_mut() {
            None => {
                bail!("pump current sensor not available");
            }
            Some(pump_ina) => {
                let raw = pump_ina.shunt_voltage()?;
                let shunt_voltage = Voltage::from_microvolts(raw.shunt_voltage_uv().abs() as f64);
                let shut_value = Resistance::from_ohms(0.05_f64);
                let current = shunt_voltage.as_volts() / shut_value.as_ohms();
                Ok(Current::from_amperes(current))
            }
        }
    }

    async fn fault(&mut self, plant: usize, enable: bool) -> FatResult<()> {
        if enable {
            self.pump_expander
                .pin_set_high(GPIOBank::Bank1, plant as u8)?;
        } else {
            self.pump_expander
                .pin_set_low(GPIOBank::Bank1, plant as u8)?;
        }
        Ok(())
    }
    async fn measure_moisture_hz(&mut self) -> FatResult<Moistures> {
        self.can_power.set_high();
        Timer::after_millis(500).await;
        let config = self.twai_config.take().context("twai config not set")?;
        let mut twai = config.into_async().start();

        if twai.is_bus_off() {
            info!("Bus offline after start, attempting recovery");
            // Re-start to initiate recovery
            twai = twai.stop().start();
        }

        let res = (async {
            Timer::after_millis(10).await;

            let mut moistures = Moistures::default();
            let _ = wait_for_can_measurements(&mut twai, &mut moistures)
                .with_timeout(Duration::from_millis(5000))
                .await;
            Ok(moistures)
        })
        .await;

        let config = twai.stop().into_blocking();
        self.twai_config.replace(config);
        self.can_power.set_low();

        // Persist any firmware build timestamps received alongside moisture data.
        if let Ok(ref moistures) = res {
            for (i, v) in moistures.sensor_a_build_minutes.iter().enumerate() {
                if v.is_some() {
                    self.sensor_a_build_minutes[i] = *v;
                }
            }
            for (i, v) in moistures.sensor_b_build_minutes.iter().enumerate() {
                if v.is_some() {
                    self.sensor_b_build_minutes[i] = *v;
                }
            }
        }

        res
    }

    async fn general_fault(&mut self, enable: bool) {
        hold_disable(23);
        self.general_fault.set_level(enable.into());
        hold_enable(23);
    }

    async fn test(&mut self) -> Result<(), FatError> {
        self.general_fault(true).await;
        Timer::after_millis(100).await;
        self.general_fault(false).await;
        Timer::after_millis(500).await;
        self.extra1.set_high();
        Timer::after_millis(500).await;
        self.extra1.set_low();
        Timer::after_millis(500).await;
        self.extra2.set_high();
        Timer::after_millis(500).await;
        self.extra2.set_low();
        Timer::after_millis(500).await;
        self.light(true).await?;
        Timer::after_millis(500).await;
        self.light(false).await?;
        Timer::after_millis(500).await;
        for i in 0..PLANT_COUNT {
            self.fault(i, true).await?;
            Timer::after_millis(500).await;
            self.fault(i, false).await?;
            Timer::after_millis(500).await;
        }
        for i in 0..PLANT_COUNT {
            self.pump(i, true).await?;
            Timer::after_millis(100).await;
            self.pump(i, false).await?;
            Timer::after_millis(100).await;
        }
        let moisture = self.measure_moisture_hz().await?;
        for plant in 0..PLANT_COUNT {
            let a = moisture.sensor_a_hz[plant].unwrap_or(0.0) as u32;
            let b = moisture.sensor_b_hz[plant].unwrap_or(0.0) as u32;
            log(LogMessage::TestSensor, a, b, &(plant + 1).to_string(), "");
        }
        Timer::after_millis(10).await;
        Ok(())
    }

    fn set_config(&mut self, config: PlantControllerConfig) {
        self.config = config;
    }

    async fn get_mptt_voltage(&mut self) -> FatResult<Voltage> {
        self.charger.get_mptt_voltage()
    }

    async fn get_mptt_current(&mut self) -> FatResult<Current> {
        self.charger.get_mppt_current()
    }

    async fn can_power(&mut self, state: bool) -> FatResult<()> {
        if state && self.can_power.is_set_low() {
            self.can_power.set_high();
        } else {
            self.can_power.set_low();
        }
        Ok(())
    }

    async fn fertilizer_pump(&mut self, enable: bool) -> FatResult<()> {
        if enable {
            self.extra2.set_high();
        } else {
            self.extra2.set_low();
        }
        Ok(())
    }

    async fn backup_config(&mut self, controller_config: &PlantControllerConfig) -> FatResult<()> {
        let mut buffer: [u8; 4096 - BACKUP_HEADER_MAX_SIZE] = [0; 4096 - BACKUP_HEADER_MAX_SIZE];
        let length = postcard::to_slice(controller_config, &mut buffer)?.len();
        info!("Writing backup config of size {}", length);
        let mut checksum = X25.digest();
        checksum.update(&buffer[..length]);
        let mut header_page_buffer = [0_u8; BACKUP_HEADER_MAX_SIZE];

        let time = self.rtc_module.get_rtc_time().await?.timestamp_millis();
        let header = BackupHeader {
            crc16: checksum.finalize(),
            timestamp: time,
            size: length as u16,
        };
        info!("Header is {:?}", header);
        postcard::to_slice(&header, &mut header_page_buffer)?;
        info!("Header is serialized");
        self.get_rtc_module().write(0, &header_page_buffer)?;
        info!("Header written");
        let mut to_write = length;
        let mut chunk: usize = 0;

        while to_write > 0 {
            self.progress(chunk as u32).await;
            let start = chunk * EEPROM_PAGE;
            let end = start + min(EEPROM_PAGE, to_write);
            let part = &buffer[start..end];
            info!(
                "Writing chunk {} of size {} to offset {}",
                chunk,
                part.len(),
                start
            );
            to_write -= part.len();
            self.get_rtc_module()
                .write((BACKUP_HEADER_MAX_SIZE + chunk * EEPROM_PAGE) as u32, part)?;
            chunk += 1;
        }
        info!("Backup complete");
        self.clear_progress().await;
        Ok(())
    }
    async fn read_backup(&mut self) -> FatResult<PlantControllerConfig> {
        let info = self.backup_info().await?;
        let mut store = alloc::vec![0_u8; info.size as usize];
        self.rtc_module
            .read(BACKUP_HEADER_MAX_SIZE as u32, store.as_mut_slice())?;
        info!("Read backup data of size {}", store.len());
        let mut checksum = X25.digest();
        info!("Calculating CRC");
        checksum.update(&store[..]);
        let crc = checksum.finalize();
        info!("CRC is {:04x}", crc);
        if crc != info.crc16 {
            warn!("CRC mismatch in backup data");
            bail!("CRC mismatch in backup data")
        }
        info!("CRC is correct");
        let decoded = postcard::from_bytes(&store[..])?;
        info!("Backup data decoded");
        Ok(decoded)
    }

    async fn backup_info(&mut self) -> FatResult<BackupHeader> {
        let mut header_page_buffer = [0_u8; BACKUP_HEADER_MAX_SIZE];
        self.get_rtc_module().read(0, &mut header_page_buffer)?;
        info!("Read header page");
        let info = postcard::take_from_bytes::<BackupHeader>(&header_page_buffer[..]);
        info!("decoding header: {:?}", info);
        let (header, _) = info.context("Could not read backup header")?;
        Ok(header)
    }

    async fn detect_sensors(&mut self, request: DetectionRequest) -> FatResult<Detection> {
        self.can_power.set_high();
        Timer::after_millis(500).await;
        let config = self.twai_config.take().context("twai config not set")?;
        let mut twai = config.into_async().start();

        if twai.is_bus_off() {
            info!("Bus offline after start, attempting recovery");
            // Re-start to initiate recovery
            twai = twai.stop().start();
        }

        let res = (async {
            Timer::after_millis(1000).await;
            info!("Sending info messages now");
            // Send a few test messages per potential sensor node
            for plant in 0..PLANT_COUNT {
                for sensor in [Sensor::A, Sensor::B] {
                    let detect = if sensor == Sensor::A {
                        request.plant[plant].sensor_a
                    } else {
                        request.plant[plant].sensor_b
                    };

                    if !detect {
                        continue;
                    }
                    let target = StandardId::new(plant_id(
                        IDENTIFY_CMD_OFFSET,
                        sensor.into(),
                        (plant + 1) as u16,
                    ))
                    .context(">> Could not create address for sensor! (plant: {}) <<")?;
                    let can_buffer = [0_u8; 0];
                    info!(
                        "Sending test message to plant {} sensor {sensor:?} with id {}",
                        plant + 1,
                        target.as_raw()
                    );
                    if let Some(frame) = EspTwaiFrame::new(target, &can_buffer) {
                        // Try a few times; we intentionally ignore rx here and rely on stub logic
                        let resu = twai
                            .transmit_async(&frame)
                            .with_timeout(Duration::from_millis(500))
                            .await;
                        match resu {
                            Ok(_) => {}
                            Err(err) => {
                                info!(
                                    "Error sending test message to plant {} sensor {sensor:?}: {err:?}",
                                    plant + 1
                                );
                            }
                        }
                    } else {
                        info!("Error building CAN frame");
                    }
                }
            }

            let mut moistures = Moistures::default();
            let _ = wait_for_can_measurements(&mut twai, &mut moistures)
                .with_timeout(Duration::from_millis(3000))
                .await;

            let result: Detection = moistures.into();

            info!("Autodetection result: {result:?}");
            Ok((result, moistures.sensor_a_build_minutes, moistures.sensor_b_build_minutes))
        })
        .await;

        let config = twai.stop().into_blocking();
        self.twai_config.replace(config);
        self.can_power.set_low();

        match res {
            Ok((detection, a_builds, b_builds)) => {
                self.sensor_a_build_minutes = a_builds;
                self.sensor_b_build_minutes = b_builds;
                Ok(detection)
            }
            Err(e) => Err(e),
        }
    }

    fn get_sensor_build_minutes(&self) -> ([Option<u32>; PLANT_COUNT], [Option<u32>; PLANT_COUNT]) {
        (self.sensor_a_build_minutes, self.sensor_b_build_minutes)
    }
}

async fn wait_for_can_measurements(
    as_async: &mut Twai<'_, Async>,
    moistures: &mut Moistures,
) -> FatResult<()> {
    loop {
        match as_async.receive_async().await {
            Ok(can_frame) => match can_frame.id() {
                Id::Standard(id) => {
                    info!("Received CAN message: {id:?}");
                    let rawid = id.as_raw();
                    match classify(rawid) {
                        None => {}
                        Some(msg) => {
                            info!(
                                "received message of kind {:?} (plant: {}, sensor: {:?})",
                                msg.0, msg.1, msg.2
                            );
                            let plant = msg.1 as usize;
                            let sensor = msg.2;
                            let data = can_frame.data();
                            if msg.0 == MessageKind::MoistureData {
                                info!("Received moisture data: {:?}", data);
                                if let Ok(bytes) = data.try_into() {
                                    let frequency = u32::from_be_bytes(bytes);
                                    match sensor {
                                        SensorSlot::A => {
                                            moistures.sensor_a_hz[plant - 1] =
                                                Some(frequency as f32);
                                        }
                                        SensorSlot::B => {
                                            moistures.sensor_b_hz[plant - 1] =
                                                Some(frequency as f32);
                                        }
                                    }
                                } else {
                                    error!("Received moisture data with invalid length: {} (expected 4)", data.len());
                                }
                            } else if msg.0 == MessageKind::FirmwareBuild {
                                info!("Received firmware build data: {:?}", data);
                                if let Ok(bytes) = data.try_into() {
                                    let build_minutes = u32::from_be_bytes(bytes);
                                    match sensor {
                                        SensorSlot::A => {
                                            moistures.sensor_a_build_minutes[plant - 1] =
                                                Some(build_minutes);
                                        }
                                        SensorSlot::B => {
                                            moistures.sensor_b_build_minutes[plant - 1] =
                                                Some(build_minutes);
                                        }
                                    }
                                } else {
                                    error!("Received firmware build data with invalid length: {} (expected 4)", data.len());
                                }
                            }
                        }
                    }
                }
                Id::Extended(ext) => {
                    warn!("Received extended ID: {ext:?}");
                }
            },
            Err(err) => {
                match err {
                    EspTwaiError::BusOff => {
                        bail!("Bus offline")
                    }
                    EspTwaiError::NonCompliantDlc(_) => {}
                    EspTwaiError::EmbeddedHAL(_) => {}
                }
                error!("Error receiving CAN message: {err:?}");
            }
        }
    }
}

impl From<Moistures> for Detection {
    fn from(value: Moistures) -> Self {
        let mut result = Detection::default();
        for (plant, sensor) in value.sensor_a_hz.iter().enumerate() {
            if sensor.is_some() {
                // Sensor responded; include build timestamp (0 = timestamp not reported)
                result.plant[plant].sensor_a =
                    Some(value.sensor_a_build_minutes[plant].unwrap_or(0));
            }
        }
        for (plant, sensor) in value.sensor_b_hz.iter().enumerate() {
            if sensor.is_some() {
                result.plant[plant].sensor_b =
                    Some(value.sensor_b_build_minutes[plant].unwrap_or(0));
            }
        }
        result
    }
}
