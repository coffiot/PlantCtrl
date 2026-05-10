use crate::fat_error::{FatError, FatResult};
use crate::hal::Box;
use alloc::string::String;
use async_trait::async_trait;
use embassy_embedded_hal::shared_bus::blocking::i2c::I2cDevice;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use esp_hal::i2c::master::I2c;
use esp_hal::Blocking;
use lib_bms_protocol::{
    BatteryState as bstate, BmsReadable, Config, FirmwareVersion, ProtocolVersion,
};
use serde::Serialize;

#[async_trait(?Send)]
pub trait BatteryInteraction {
    async fn get_state(&mut self) -> FatResult<BatteryState>;
    async fn get_firmware(&mut self) -> FatResult<FirmwareVersion>;
    async fn get_protocol(&mut self) -> FatResult<ProtocolVersion>;
    async fn reset(&mut self) -> FatResult<()>;
}

#[derive(Debug, Serialize, Clone)]
pub struct BatteryInfo {
    pub voltage_mv: Option<u32>,
    pub avg_current_ma: Option<i32>,
    pub design_mah: Option<u32>,
    pub remaining_mah: Option<u32>,
    pub soc_pct: Option<f32>,
    pub soh_pct: Option<f32>,
    pub temperature_c: Option<i32>,
    pub error: Option<BatteryError>,
}

#[derive(Debug, Serialize, Clone)]
#[serde(tag = "kind")]
pub enum BatteryError {
    NoBatteryMonitor,
    CommunicationError { message: String },
}

#[derive(Debug, Serialize)]
pub enum BatteryState {
    Unknown,
    Info(BatteryInfo),
}

/// If no battery monitor is installed this implementation will be used
pub struct NoBatteryMonitor {}
#[async_trait(?Send)]
impl BatteryInteraction for NoBatteryMonitor {
    async fn get_state(&mut self) -> FatResult<BatteryState> {
        Ok(BatteryState::Unknown)
    }

    async fn get_firmware(&mut self) -> FatResult<FirmwareVersion> {
        Err(FatError::NoBatteryMonitor)
    }

    async fn get_protocol(&mut self) -> FatResult<ProtocolVersion> {
        Err(FatError::NoBatteryMonitor)
    }

    async fn reset(&mut self) -> FatResult<()> {
        Err(FatError::NoBatteryMonitor)
    }
}

//TODO implement this battery monitor kind once controller is complete
#[allow(dead_code)]
pub struct WchI2cSlave {}

pub struct WCHI2CSlave<'a> {
    pub(crate) i2c: I2cDevice<'a, CriticalSectionRawMutex, I2c<'a, Blocking>>,
}

#[async_trait(?Send)]
impl BatteryInteraction for WCHI2CSlave<'_> {
    async fn get_state(&mut self) -> FatResult<BatteryState> {
        let state = bstate::read_from_i2c(&mut self.i2c)?;
        let config = Config::read_from_i2c(&mut self.i2c)?;

        let state_of_charge =
            state.remaining_capacity_mah as f32 * 100. / state.lifetime_capacity_mah as f32;
        let state_of_health = state.lifetime_capacity_mah as f32 / config.capacity_mah as f32 * 100.;

        Ok(BatteryState::Info(BatteryInfo {
            voltage_mv: Some(state.current_mv),
            avg_current_ma: Some(1337),
            design_mah: Some(config.capacity_mah),
            remaining_mah: Some(state.remaining_capacity_mah),
            soc_pct: Some(state_of_charge),
            soh_pct: Some(state_of_health),
            temperature_c: Some(state.temperature_celcius),
            error: None
        }))
    }

    async fn get_firmware(&mut self) -> FatResult<FirmwareVersion> {
        todo!()
    }

    async fn get_protocol(&mut self) -> FatResult<ProtocolVersion> {
        todo!()
    }

    async fn reset(&mut self) -> FatResult<()> {
        todo!()
    }
}
