use crate::bail;
use crate::fat_error::FatError;
use crate::hal::{ADC1, TANK_MULTI_SAMPLE};
use core::cell::RefCell;
use embassy_sync::blocking_mutex::CriticalSectionMutex;
use embassy_time::Timer;
use esp_hal::analog::adc::{Adc, AdcCalLine, AdcConfig, AdcPin, Attenuation};
use esp_hal::delay::Delay;
use esp_hal::gpio::{DriveMode, Flex, Input, InputConfig, Output, OutputConfig, Pull};
use esp_hal::pcnt::channel::CtrlMode::Keep;
use esp_hal::pcnt::channel::EdgeMode::{Hold, Increment};
use esp_hal::pcnt::unit::Unit;
use esp_hal::peripherals::GPIO5;
use esp_hal::Async;
use log::info;
use onewire::{ds18b20, Device, DeviceSearch, OneWire, DS18B20};
use portable_atomic::{AtomicUsize, Ordering};

unsafe impl Send for TankSensor<'_> {}

static FLOW_OVERFLOW_COUNTER: AtomicUsize = AtomicUsize::new(0);
static FLOW_UNIT: CriticalSectionMutex<RefCell<Option<Unit<'static, 1>>>> =
    CriticalSectionMutex::new(RefCell::new(None));

pub struct TankSensor<'a> {
    one_wire_bus: OneWire<Flex<'a>>,
    tank_channel: Adc<'a, ADC1<'a>, Async>,
    tank_power: Output<'a>,
    tank_pin: AdcPin<GPIO5<'a>, ADC1<'a>, AdcCalLine<ADC1<'a>>>,
}

impl<'a> TankSensor<'a> {
    pub(crate) fn create(
        mut one_wire_pin: Flex<'a>,
        adc1: ADC1<'a>,
        gpio5: GPIO5<'a>,
        tank_power: Output<'a>,
        flow_sensor: Input,
        pcnt1: Unit<'static, 1>,
    ) -> Result<TankSensor<'a>, FatError> {
        one_wire_pin.apply_output_config(
            &OutputConfig::default()
                .with_drive_mode(DriveMode::OpenDrain)
                .with_pull(Pull::None),
        );
        one_wire_pin.apply_input_config(&InputConfig::default().with_pull(Pull::None));
        one_wire_pin.set_high();
        one_wire_pin.set_input_enable(true);
        one_wire_pin.set_output_enable(true);

        let mut adc1_config = AdcConfig::new();
        let tank_pin =
            adc1_config.enable_pin_with_cal::<_, AdcCalLine<_>>(gpio5, Attenuation::_11dB);
        let tank_channel = Adc::new(adc1, adc1_config).into_async();

        let one_wire_bus = OneWire::new(one_wire_pin, false);

        pcnt1.set_high_limit(Some(i16::MAX))?;

        let ch0 = &pcnt1.channel0;
        ch0.set_edge_signal(flow_sensor.peripheral_input());
        ch0.set_input_mode(Hold, Increment);
        ch0.set_ctrl_mode(Keep, Keep);

        pcnt1.listen();

        FLOW_UNIT.lock(|refcell| {
            refcell.borrow_mut().replace(pcnt1);
        });

        Ok(TankSensor {
            one_wire_bus,
            tank_channel,
            tank_power,
            tank_pin,
        })
    }

    pub fn reset_flow_meter(&mut self) {
        FLOW_OVERFLOW_COUNTER.store(0, Ordering::SeqCst);
        FLOW_UNIT.lock(|refcell| {
            if let Some(unit) = refcell.borrow_mut().as_mut() {
                unit.pause();
                unit.clear();
            }
        });
    }

    pub fn start_flow_meter(&mut self) {
        FLOW_UNIT.lock(|refcell| {
            if let Some(unit) = refcell.borrow_mut().as_mut() {
                unit.resume();
            }
        });
    }

    pub fn get_flow_meter_value(&mut self) -> i16 {
        FLOW_UNIT.lock(|refcell| {
            refcell.borrow_mut().as_mut().map_or(0, |unit| unit.value())
        })
    }

    pub fn stop_flow_meter(&mut self) -> i16 {
        FLOW_UNIT.lock(|refcell| {
            let mut borrowed = refcell.borrow_mut();
            if let Some(unit) = borrowed.as_mut() {
                let val = unit.value();
                unit.pause();
                val
            } else {
                0
            }
        })
    }

    pub fn get_full_flow_count(&self) -> u32 {
        let current = FLOW_UNIT.lock(|refcell| {
            refcell.borrow().as_ref().map_or(0, |unit| unit.value() as u32)
        });
        let overflowed = FLOW_OVERFLOW_COUNTER.load(Ordering::SeqCst) as u32;
        overflowed * (i16::MAX.wrapping_add(1) as u32) + current
    }

    pub async fn water_temperature_c(&mut self) -> Result<f32, FatError> {
        //multisample should be moved to water_temperature_c
        let mut attempt = 1;
        let mut delay = Delay::new();

        let presence = self.one_wire_bus.reset(&mut delay)?;
        info!("OneWire: reset presence pulse = {}", presence);
        if !presence {
            info!("OneWire: no device responded to reset — check pull-up resistor and wiring");
        }

        let mut search = DeviceSearch::new();
        let mut water_temp_sensor: Option<Device> = None;
        let mut devices_found = 0u8;
        while let Some(device) = self.one_wire_bus.search_next(&mut search, &mut delay)? {
            devices_found += 1;
            info!(
                "OneWire: found device #{} family=0x{:02X} addr={:02X?}",
                devices_found, device.address[0], device.address
            );
            if device.address[0] == ds18b20::FAMILY_CODE {
                water_temp_sensor = Some(device);
                break;
            } else {
                info!("OneWire: skipping device — not a DS18B20 (family 0x{:02X} != 0x{:02X})", device.address[0], ds18b20::FAMILY_CODE);
            }
        }
        if devices_found == 0 {
            info!("OneWire: search found zero devices on the bus");
        }

        match water_temp_sensor {
            Some(device) => {
                info!("Found one wire device: {:?}", device);
                let mut water_temp_sensor = DS18B20::new(device)?;

                let water_temp: Result<f32, FatError> = loop {
                    let temp = self
                        .single_temperature_c(&mut water_temp_sensor, &mut delay)
                        .await;
                    match &temp {
                        Ok(res) => {
                            info!("Water temp is {}", res);
                            break temp;
                        }
                        Err(err) => {
                            info!("Could not get water temp {} attempt {}", err, attempt)
                        }
                    }
                    if attempt == 5 {
                        break temp;
                    }
                    attempt += 1;
                };
                water_temp
            }
            None => {
                bail!("Not found any one wire Ds18b20");
            }
        }
    }

    async fn single_temperature_c(
        &mut self,
        sensor: &mut DS18B20,
        delay: &mut Delay,
    ) -> Result<f32, FatError> {
        let resolution = sensor.measure_temperature(&mut self.one_wire_bus, delay)?;
        Timer::after_millis(resolution.time_ms() as u64).await;
        let temperature = sensor.read_temperature(&mut self.one_wire_bus, delay)? as f32;
        if temperature == 85_f32 {
            bail!("Ds18b20 dummy temperature returned");
        }
        Ok(temperature / 10_f32)
    }

    pub async fn tank_sensor_voltage(&mut self) -> Result<f32, FatError> {
        self.tank_power.set_high();
        //let stabilize
        Timer::after_millis(100).await;

        let mut store = [0_u16; TANK_MULTI_SAMPLE];
        for sample in store.iter_mut() {
            *sample = self.tank_channel.read_oneshot(&mut self.tank_pin).await;
            //force yield between successful samples
            Timer::after_millis(10).await;
        }
        self.tank_power.set_low();

        store.sort();
        let median_mv = store[TANK_MULTI_SAMPLE / 2] as f32;
        Ok(median_mv / 1000.0)
    }
}

#[esp_hal::handler]
pub fn flow_interrupt_handler() {
    FLOW_UNIT.lock(|refcell| {
        if let Some(unit) = refcell.borrow_mut().as_mut() {
            if unit.interrupt_is_set() {
                let events = unit.events();
                if events.high_limit {
                    FLOW_OVERFLOW_COUNTER.fetch_add(1, Ordering::SeqCst);
                }
                unit.reset_interrupt();
            }
        }
    });
}
