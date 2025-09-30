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
use can_api::RequestMoisture;
use embassy_embedded_hal::shared_bus::blocking::i2c::I2cDevice;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_time::{Instant, Timer};
use embedded_can::Frame;
use esp_hal::gpio::Output;
use esp_hal::i2c::master::I2c;
use esp_hal::pcnt::unit::Unit;
use esp_hal::twai::{EspTwaiFrame, StandardId, Twai, TwaiConfiguration};
use esp_hal::Blocking;
use log::info;
use pca9535::{GPIOBank, Pca9535Immediate, StandardExpanderInterface};

const REPEAT_MOIST_MEASURE: usize = 10;

#[async_trait]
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

#[async_trait]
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
    async fn inner_can(
        plant: usize,
        sensor: Sensor,
        twai: &mut Twai<'static, Blocking>,
    ) -> FatResult<f32> {
        let can_sensor: can_api::Sensor = sensor.into();
        let request = RequestMoisture { sensor: can_sensor };
        let mut can_buffer = [0_u8; 8];
        let config = config::standard();
        let encoded = bincode::encode_into_slice(&request, &mut can_buffer, config)?;

        let address = StandardId::new(can_api::SENSOR_BASE_ADDRESS + plant as u16)
            .context(">> Could not create address for sensor! (plant: {}) <<")?;
        let request = EspTwaiFrame::new(address, &can_buffer[0..encoded])
            .context("Error building CAN frame")?;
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

impl From<Sensor> for can_api::Sensor {
    fn from(value: Sensor) -> Self {
        match value {
            Sensor::A => can_api::Sensor::A,
            Sensor::B => can_api::Sensor::B,
        }
    }
}
