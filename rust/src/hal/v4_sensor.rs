use crate::bail;
use crate::fat_error::{ContextExt, FatError, FatResult};
use crate::hal::can_api::ResponseMoisture;
use crate::hal::Sensor;
use crate::hal::{can_api, Box};
use crate::log::{LogMessage, LOG_ACCESS};
use alloc::format;
use alloc::string::ToString;
use async_trait::async_trait;
use bincode::config;
use bincode::error::DecodeError;
use embassy_embedded_hal::shared_bus::blocking::i2c::I2cDevice;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_time::{Instant, Timer, WithTimeout};
use embedded_can::Frame;
use esp_hal::gpio::Output;
use esp_hal::i2c::master::I2c;
use esp_hal::pcnt::unit::Unit;
use esp_hal::twai::{EspTwaiFrame, StandardId, Twai, TwaiConfiguration};
use esp_hal::{Async, Blocking};
use log::info;
use pca9535::{GPIOBank, Pca9535Immediate, StandardExpanderInterface};

const REPEAT_MOIST_MEASURE: usize = 10;

#[async_trait(?Send)]
pub trait SensorInteraction {
    async fn measure_moisture_hz(&mut self, plant: usize, sensor: Sensor) -> FatResult<f32>;
}

const MS0: u8 = 1_u8;
const MS1: u8 = 0_u8;
const MS2: u8 = 3_u8;
const MS3: u8 = 4_u8;
const MS4: u8 = 2_u8;
const SENSOR_ON: u8 = 5_u8;

pub enum SensorImpl {
    PulseCounter {
        signal_counter: Unit<'static, 0>,
        sensor_expander:
            Pca9535Immediate<I2cDevice<'static, CriticalSectionRawMutex, I2c<'static, Blocking>>>,
    },
    CanBus {
        twai_config: Option<TwaiConfiguration<'static, Blocking>>,
        can_power: Output<'static>,
    },
}

#[async_trait(?Send)]
impl SensorInteraction for SensorImpl {
    async fn measure_moisture_hz(&mut self, plant: usize, sensor: Sensor) -> FatResult<f32> {
        match self {
            SensorImpl::PulseCounter {
                signal_counter,
                sensor_expander,
                ..
            } => {
                let mut results = [0_f32; REPEAT_MOIST_MEASURE];
                for repeat in 0..REPEAT_MOIST_MEASURE {
                    signal_counter.pause();
                    signal_counter.clear();

                    //Disable all
                    sensor_expander.pin_set_high(GPIOBank::Bank0, MS4)?;

                    let sensor_channel = match sensor {
                        Sensor::A => plant as u32,
                        Sensor::B => (15 - plant) as u32,
                    };

                    let is_bit_set = |b: u8| -> bool { sensor_channel & (1 << b) != 0 };
                    if is_bit_set(0) {
                        sensor_expander.pin_set_high(GPIOBank::Bank0, MS0)?;
                    } else {
                        sensor_expander.pin_set_low(GPIOBank::Bank0, MS0)?;
                    }
                    if is_bit_set(1) {
                        sensor_expander.pin_set_high(GPIOBank::Bank0, MS1)?;
                    } else {
                        sensor_expander.pin_set_low(GPIOBank::Bank0, MS1)?;
                    }
                    if is_bit_set(2) {
                        sensor_expander.pin_set_high(GPIOBank::Bank0, MS2)?;
                    } else {
                        sensor_expander.pin_set_low(GPIOBank::Bank0, MS2)?;
                    }
                    if is_bit_set(3) {
                        sensor_expander.pin_set_high(GPIOBank::Bank0, MS3)?;
                    } else {
                        sensor_expander.pin_set_low(GPIOBank::Bank0, MS3)?;
                    }

                    sensor_expander.pin_set_low(GPIOBank::Bank0, MS4)?;
                    sensor_expander.pin_set_high(GPIOBank::Bank0, SENSOR_ON)?;

                    let measurement = 100; // TODO what is this scaling factor? what is its purpose?
                    let factor = 1000f32 / measurement as f32;

                    //give some time to stabilize
                    Timer::after_millis(10).await;
                    signal_counter.resume();
                    Timer::after_millis(measurement).await;
                    signal_counter.pause();
                    sensor_expander.pin_set_high(GPIOBank::Bank0, MS4)?;
                    sensor_expander.pin_set_low(GPIOBank::Bank0, SENSOR_ON)?;
                    sensor_expander.pin_set_low(GPIOBank::Bank0, MS0)?;
                    sensor_expander.pin_set_low(GPIOBank::Bank0, MS1)?;
                    sensor_expander.pin_set_low(GPIOBank::Bank0, MS2)?;
                    sensor_expander.pin_set_low(GPIOBank::Bank0, MS3)?;
                    Timer::after_millis(10).await;
                    let unscaled = 1337; //signal_counter.get_counter_value()? as i32;
                    let hz = unscaled as f32 * factor;
                    LOG_ACCESS
                        .lock()
                        .await
                        .log(
                            LogMessage::RawMeasure,
                            unscaled as u32,
                            hz as u32,
                            &plant.to_string(),
                            &format!("{sensor:?}"),
                        )
                        .await;
                    results[repeat] = hz;
                }
                results.sort_by(|a, b| a.partial_cmp(b).unwrap()); // floats don't seem to implement total_ord

                let mid = results.len() / 2;
                let median = results[mid];
                Ok(median)
            }

            SensorImpl::CanBus {
                twai_config,
                can_power,
            } => {
                can_power.set_high();
                let config = twai_config.take().expect("twai config not set");
                let mut twai = config.start();

                loop {
                    let rec = twai.receive();
                    match rec {
                        Ok(_) => {}
                        Err(err) => {
                            info!("Error receiving CAN message: {:?}", err);
                            break;
                        }
                    }
                }

                Timer::after_millis(10).await;
                let can = Self::inner_can(plant, sensor, &mut twai).await;

                can_power.set_low();

                let config = twai.stop();
                twai_config.replace(config);

                let value = can?;
                Ok(value)
            }
        }
    }
}

impl SensorImpl {
    pub async fn autodetect(&mut self) -> FatResult<[(bool, bool); crate::hal::PLANT_COUNT]> {
        match self {
            SensorImpl::PulseCounter { .. } => {
                bail!("Only CAN bus implementation supports autodetection")
            }
            SensorImpl::CanBus {
                twai_config,
                can_power,
            } => {
                // Power on CAN transceiver and start controller
                can_power.set_high();
                let mut config = twai_config.take().expect("twai config not set");
                let mut as_async = config.into_async().start();
                Timer::after_millis(10).await;


                // Give CAN some time to stabilize
                Timer::after_millis(10).await;

                // Send a few test messages per potential sensor node
                for plant in 0..crate::hal::PLANT_COUNT {
                    for sensor in [Sensor::A, Sensor::B] {
                        // Reuse CAN addressing scheme from moisture request
                        let can_buffer = [0_u8; 8];
                        let cfg = config::standard();
                        if let Some(address) =
                            StandardId::new(can_api::SENSOR_BASE_ADDRESS + plant as u16)
                        {
                            if let Some(frame) = EspTwaiFrame::new(address, &can_buffer) {
                                // Try a few times; we intentionally ignore rx here and rely on stub logic
                                let resu = as_async.transmit_async(&frame).await;
                                match resu {
                                    Ok(_) => {
                                        info!(
                                            "Sent test message to plant {} sensor {:?}",
                                            plant, sensor
                                        );
                                    }
                                    Err(err) => {
                                        info!("Error sending test message to plant {} sensor {:?}: {:?}", plant, sensor, err);
                                    }
                                }
                            } else {
                                info!("Error building CAN frame");
                            }
                        } else {
                            info!("Error creating address for sensor");
                        }
                    }
                }
                // Poll for messages for ~100 ms
                let detect_timeout = Instant::now()
                    .checked_add(embassy_time::Duration::from_millis(100))
                    .unwrap();

                loop {
                    match as_async.receive() {
                        Ok(or) => {
                            info!("Received CAN message: {:?}", or);
                        }
                        Err(nb::Error::WouldBlock) => {
                            if Instant::now() > detect_timeout {
                                break;
                            }
                            Timer::after_millis(10).await;
                        }
                        Err(nb::Error::Other(err)) => {
                            info!("Error receiving CAN message: {:?}", err);
                            break;
                        }
                    }
                }

                // Wait for acknowledgements on the bus (stub: just wait 5 seconds)
                Timer::after_millis(5_000).await;
                // Stop CAN and power down
                let config = as_async.stop().into_blocking();
                can_power.set_low();
                twai_config.replace(config);

                // Stub: return no detections yet
                let mut result = [(false, false); crate::hal::PLANT_COUNT];
                Ok(result)
            }
        }
    }

    async fn inner_can(
        plant: usize,
        sensor: Sensor,
        twai: &mut Twai<'static, Blocking>,
    ) -> FatResult<f32> {
        let can_sensor: Sensor = sensor.into();
        //let request = RequestMoisture { sensor: can_sensor };
        let can_buffer = [0_u8; 8];
        let config = config::standard();
        //let encoded = bincode::encode_into_slice(&request, &mut can_buffer, config)?;

        let address = StandardId::new(can_api::SENSOR_BASE_ADDRESS + plant as u16)
            .context(">> Could not create address for sensor! (plant: {}) <<")?;
        let request =
            EspTwaiFrame::new(address, &can_buffer[0..8]).context("Error building CAN frame")?;
        twai.transmit(&request)?;

        let timeout = Instant::now()
            .checked_add(embassy_time::Duration::from_millis(100))
            .context("Timeout")?;
        loop {
            let answer = twai.receive();
            match answer {
                Ok(answer) => {
                    let data = EspTwaiFrame::data(&answer);
                    let response: Result<(ResponseMoisture, usize), DecodeError> =
                        bincode::decode_from_slice(&data, config);
                    info!("Can answer {response:?}");
                    let value = response?.0;
                    if (value.plant as usize) != plant {
                        bail!(
                            "Received answer for wrong plant! Expected: {}, got: {}",
                            plant,
                            value.plant
                        );
                    }
                    if value.sensor != can_sensor {
                        bail!(
                            "Received answer for wrong sensor! Expected: {:?}, got: {:?}",
                            can_sensor,
                            value.sensor
                        );
                    }
                    return Ok(value.hz as f32);
                }
                Err(error) => match error {
                    nb::Error::Other(error) => {
                        return Err(FatError::CanBusError { error });
                    }
                    nb::Error::WouldBlock => {
                        if Instant::now() > timeout {
                            bail!("Timeout waiting for CAN answer");
                        }
                        Timer::after_millis(10).await;
                    }
                },
            }
        }
    }
}
