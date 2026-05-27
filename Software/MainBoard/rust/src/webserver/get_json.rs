use crate::fat_error::{FatError, FatResult};
use crate::hal::PLANT_COUNT;
use crate::log::LogMessage;
use crate::plant_state::{MoistureSensorState, PlantState};
use crate::tank::determine_tank_state;
use crate::{get_version, BOARD_ACCESS};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use chrono_tz::Tz;
use core::str::FromStr;
use edge_http::io::server::Connection;
use edge_nal::io::{Read, Write};
use log::info;
use serde::Serialize;

#[derive(Serialize, Debug)]
struct LoadData<'a> {
    rtc: &'a str,
    native: &'a str,
}
#[derive(Serialize, Debug)]
struct Moistures {
    moisture_a: Vec<String>,
    moisture_b: Vec<String>,
    sensor_a_build_minutes: Vec<Option<u32>>,
    sensor_b_build_minutes: Vec<Option<u32>>,
}
#[derive(Serialize, Debug)]
struct SolarState {
    mppt_voltage: f32,
    mppt_current: f32,
    is_day: bool,
}
pub(crate) async fn get_live_moisture<T, const N: usize>(
    _request: &mut Connection<'_, T, N>,
) -> FatResult<Option<String>>
where
    T: Read + Write,
{
    let mut board = BOARD_ACCESS.get().await.lock().await;
    let moistures = board.board_hal.measure_moisture_hz().await?;
    let mut plant_state = Vec::new();
    for i in 0..PLANT_COUNT {
        plant_state.push(PlantState::interpret_raw_values(moistures, i, &mut board).await);
    }
    let a = Vec::from_iter(plant_state.iter().map(|s| match &s.sensor_a {
        MoistureSensorState::MoistureValue {
            hz: raw_hz,
            moisture_percent,
        } => {
            format!("{moisture_percent:.2}% {raw_hz}hz",)
        }
        MoistureSensorState::SensorError(err) => format!("{err:?}"),
        MoistureSensorState::NoMessage => "No Message".to_string(),
    }));
    let b = Vec::from_iter(plant_state.iter().map(|s| match &s.sensor_b {
        MoistureSensorState::MoistureValue {
            hz: raw_hz,
            moisture_percent,
        } => {
            format!("{moisture_percent:.2}% {raw_hz}hz",)
        }
        MoistureSensorState::SensorError(err) => format!("{err:?}"),
        MoistureSensorState::NoMessage => "No Message".to_string(),
    }));

    let sensor_a_build_minutes: Vec<Option<u32>> = plant_state
        .iter()
        .map(|s| s.sensor_a_firmware_build_minutes)
        .collect();
    let sensor_b_build_minutes: Vec<Option<u32>> = plant_state
        .iter()
        .map(|s| s.sensor_b_firmware_build_minutes)
        .collect();

    let data = Moistures {
        moisture_a: a,
        moisture_b: b,
        sensor_a_build_minutes,
        sensor_b_build_minutes,
    };
    let json = serde_json::to_string(&data)?;

    Ok(Some(json))
}

pub(crate) async fn tank_info<T, const N: usize>(
    _request: &mut Connection<'_, T, N>,
) -> Result<Option<String>, FatError>
where
    T: Read + Write,
{
    let mut board = BOARD_ACCESS.get().await.lock().await;
    let tank_state = determine_tank_state(&mut board).await;
    let water_temp: FatResult<f32> = board.board_hal.get_tank_sensor().water_temperature_c().await;
    Ok(Some(serde_json::to_string(&tank_state.as_mqtt_info(
        &board.board_hal.get_config().tank,
        &water_temp,
    ))?))
}

pub(crate) async fn get_timezones() -> FatResult<Option<String>> {
    // Get all timezones compiled into the binary from chrono-tz
    let timezones: Vec<&'static str> = chrono_tz::TZ_VARIANTS.iter().map(|tz| tz.name()).collect();
    let json = serde_json::to_string(&timezones)?;
    Ok(Some(json))
}

pub(crate) async fn get_solar_state<T, const N: usize>(
    _request: &mut Connection<'_, T, N>,
) -> FatResult<Option<String>> {
    let mut board = BOARD_ACCESS.get().await.lock().await;
    let state = SolarState {
        mppt_voltage: board.board_hal.get_mptt_voltage().await?.as_millivolts() as f32,
        mppt_current: board.board_hal.get_mptt_current().await?.as_milliamperes() as f32,
        is_day: board.board_hal.is_day(),
    };
    Ok(Some(serde_json::to_string(&state)?))
}

pub(crate) async fn get_firmware_info_web<T, const N: usize>(
    _request: &mut Connection<'_, T, N>,
) -> FatResult<Option<String>> {
    let mut board = BOARD_ACCESS.get().await.lock().await;
    Ok(Some(serde_json::to_string(&get_version(&mut board).await)?))
}

/// Return the current in-memory config, or — when `saveidx` is `Some(idx)` —
/// the JSON stored in save slot `idx`.
pub(crate) async fn get_config<T, const N: usize>(
    _request: &mut Connection<'_, T, N>,
    saveidx: Option<usize>,
) -> FatResult<Option<String>> {
    let mut board = BOARD_ACCESS.get().await.lock().await;
    let json = match saveidx {
        None => serde_json::to_string(board.board_hal.get_config())?,
        Some(idx) => board.board_hal.get_esp().load_config_slot(idx).await?,
    };
    Ok(Some(json))
}

/// Return a JSON array describing every valid save slot on flash.
pub(crate) async fn list_saves<T, const N: usize>(
    _request: &mut Connection<'_, T, N>,
) -> FatResult<Option<String>> {
    let mut board = BOARD_ACCESS.get().await.lock().await;
    let saves = board.board_hal.get_esp().list_saves().await?;
    Ok(Some(serde_json::to_string(&saves)?))
}

/// Erase (delete) a single save slot by index.
pub(crate) async fn delete_save<T, const N: usize>(
    _request: &mut Connection<'_, T, N>,
    idx: usize,
) -> FatResult<Option<String>> {
    let mut board = BOARD_ACCESS.get().await.lock().await;
    board.board_hal.get_esp().delete_save_slot(idx).await?;
    Ok(None)
}

pub(crate) async fn get_battery_state<T, const N: usize>(
    _request: &mut Connection<'_, T, N>,
) -> FatResult<Option<String>> {
    let mut board = BOARD_ACCESS.get().await.lock().await;
    let battery_state = board.board_hal.get_battery_monitor().get_state().await?;
    Ok(Some(serde_json::to_string(&battery_state)?))
}

pub(crate) async fn get_time<T, const N: usize>(
    _request: &mut Connection<'_, T, N>,
) -> FatResult<Option<String>> {
    let mut board = BOARD_ACCESS.get().await.lock().await;
    let conf = board.board_hal.get_config();

    let tz: Tz = match conf.timezone.as_ref() {
        None => Tz::UTC,
        Some(tz_string) => match Tz::from_str(tz_string) {
            Ok(tz) => tz,
            Err(err) => {
                info!("failed parsing timezone {err}");
                Tz::UTC
            }
        },
    };

    let native = board
        .board_hal
        .get_time()
        .await
        .with_timezone(&tz)
        .to_rfc3339();

    let rtc = match board.board_hal.get_rtc_module().get_rtc_time().await {
        Ok(time) => time.with_timezone(&tz).to_rfc3339(),
        Err(err) => {
            format!("Error getting time: {err}")
        }
    };

    let data = LoadData {
        rtc: rtc.as_str(),
        native: native.as_str(),
    };
    let json = serde_json::to_string(&data)?;

    Ok(Some(json))
}

pub(crate) async fn get_log_localization_config<T, const N: usize>(
    _request: &mut Connection<'_, T, N>,
) -> FatResult<Option<String>> {
    Ok(Some(serde_json::to_string(
        &LogMessage::log_localisation_config(),
    )?))
}

/// Return Wi-Fi scan details including signal strength (RSSI)
pub(crate) async fn get_wifi_details<T, const N: usize>(
    _request: &mut Connection<'_, T, N>,
) -> FatResult<Option<String>> {
    let mut board = BOARD_ACCESS.get().await.lock().await;
    let wifi_details = board.board_hal.get_esp().wifi_scan_details().await?;
    Ok(Some(serde_json::to_string(&wifi_details)?))
}
