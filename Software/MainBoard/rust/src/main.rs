#![no_std]
#![no_main]
#![feature(never_type)]
#![feature(string_from_utf8_lossy_owned)]
#![feature(impl_trait_in_assoc_type)]
#![deny(
    clippy::mem_forget,
    reason = "mem::forget is generally not safe to do with esp_hal types, especially those \
    holding buffers for the duration of a data transfer."
)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//TODO insert version here and read it in other parts, also read this for the ota webview
esp_bootloader_esp_idf::esp_app_desc!();
use esp_backtrace as _;

use crate::config::{NetworkConfig, PlantConfig, PlantControllerConfig};
use crate::fat_error::FatResult;
use crate::hal::esp::MQTT_STAY_ALIVE;
use crate::hal::PROGRESS_ACTIVE;
use crate::log::log;
use crate::tank::{determine_tank_state, TankError, TankState, WATER_FROZEN_THRESH};
use crate::webserver::http_server;
use crate::{
    config::BoardVersion::Initial,
    hal::{PlantHal, HAL, PLANT_COUNT},
};
use ::log::{error, info, warn};
use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use alloc::{format, vec};
use chrono::{DateTime, Datelike, Timelike, Utc};
use chrono_tz::Tz::{self, UTC};
use core::sync::atomic::{AtomicBool, Ordering};
use embassy_executor::Spawner;
use embassy_net::Stack;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::{Mutex, MutexGuard};
use embassy_sync::once_lock::OnceLock;
use embassy_time::{Duration, Instant, Timer};
use esp_hal::rom::ets_delay_us;
use esp_hal::system::software_reset;
use esp_println::println;
use hal::battery::BatteryState;
use log::LogMessage;
use option_lock::OptionLock;
use plant_state::PlantState;
use serde::{Deserialize, Serialize};

#[no_mangle]
extern "C" fn custom_halt() -> ! {
    println!("Fatal error occurred. Restarting in 10 seconds...");

    for _delay in 0..30 {
        ets_delay_us(1_000_000);
    }
    println!("resetting");
    //give serial transmit time to finish
    ets_delay_us(500_000);
    software_reset()
}

//use tank::*;
mod config;
mod fat_error;
mod hal;
mod log;
mod plant_state;
mod tank;
mod webserver;

extern crate alloc;
//mod webserver;

pub static BOARD_ACCESS: OnceLock<Mutex<CriticalSectionRawMutex, HAL<'static>>> = OnceLock::new();

#[derive(Serialize, Deserialize, Debug, PartialEq)]
enum WaitType {
    MissingConfig,
    ConfigButton,
    MqttConfig,
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Solar {
    current_ma: u32,
    voltage_ma: u32,
}

impl WaitType {
    fn blink_pattern(&self) -> u64 {
        match self {
            WaitType::MissingConfig => 500_u64,
            WaitType::ConfigButton => 100_u64,
            WaitType::MqttConfig => 200_u64,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Default)]
/// Light State tracking data for mqtt
struct LightState {
    /// is enabled in config
    enabled: bool,
    /// led is on
    active: bool,
    /// led should not be on at this time of day
    out_of_work_hour: bool,
    /// the battery is low so do not use led
    battery_low: bool,
    /// the sun is up
    is_day: bool,
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Default)]
///mqtt struct to track pump activities
struct PumpInfo {
    enabled: bool,
    pump_ineffective: bool,
    median_current_ma: u16,
    max_current_ma: u16,
    min_current_ma: u16,
    error: String,
    flow_raw: u32,
    flow_ml: f32,
}

#[derive(Serialize)]
pub struct PumpResult {
    median_current_ma: u16,
    max_current_ma: u16,
    min_current_ma: u16,
    error: String,
    flow_value_ml: f32,
    flow_value_count: u32,
    pump_time_s: u16,
    overcurrent_ma: Option<u16>,
}

#[derive(Serialize, Debug, PartialEq)]
enum SntpMode {
    Offline,
    Sync { current: DateTime<Utc> },
}

#[derive(Serialize, Debug, PartialEq)]
enum NetworkMode {
    Wifi {
        sntp: SntpMode,
        mqtt: bool,
        ip_address: String,
    },
    Offline,
}

async fn safe_main(spawner: Spawner) -> FatResult<()> {
    info!("Startup Rust");

    let mut to_config = false;
    let mut board = BOARD_ACCESS.get().await.lock().await;

    let version = get_version(&mut board).await;
    info!(
        "Version using git has {} build on {}",
        version.git_hash, version.build_time
    );

    board.board_hal.general_fault(false).await;
    let cur = match board.board_hal.get_rtc_module().get_rtc_time().await {
        Ok(value) => {
            {
                board
                    .board_hal
                    .get_esp()
                    .rtc
                    .set_current_time_us(value.timestamp_micros() as u64);
            }
            value
        }
        Err(err) => {
            info!("rtc module error: {err:?}");
            board.board_hal.general_fault(true).await;
            board.board_hal.get_time().await
        }
    };

    //check if we know the time current > 2020 (plausibility checks, this code is newer than 2020)
    if cur.year() < 2020 {
        to_config = true;
        log(LogMessage::YearInplausibleForceConfig, 0, 0, "", "");
    }
    info!("cur is {cur}");
    match update_charge_indicator(&mut board).await {
        Ok(_) => {}
        Err(error) => {
            board.board_hal.general_fault(true).await;
            error!("Error updating charge indicator: {error}");
            log(LogMessage::MPPTError, 0, 0, "", "");
            let _ = board.board_hal.set_charge_indicator(false).await;
        }
    }
    if board.board_hal.get_esp().get_restart_to_conf() {
        log(LogMessage::ConfigModeSoftwareOverride, 0, 0, "", "");
        for _i in 0..2 {
            board.board_hal.general_fault(true).await;
            Timer::after_millis(100).await;
            board.board_hal.general_fault(false).await;
            Timer::after_millis(100).await;
        }
        to_config = true;
        board.board_hal.general_fault(true).await;
        board.board_hal.get_esp().set_restart_to_conf(false);
    } else if board.board_hal.get_esp().mode_override_pressed() {
        board.board_hal.general_fault(true).await;
        log(LogMessage::ConfigModeButtonOverride, 0, 0, "", "");
        for _i in 0..5 {
            board.board_hal.general_fault(true).await;
            Timer::after_millis(100).await;
            board.board_hal.general_fault(false).await;
            Timer::after_millis(100).await;
        }

        if board.board_hal.get_esp().mode_override_pressed() {
            board.board_hal.general_fault(true).await;
            to_config = true;
        } else {
            board.board_hal.general_fault(false).await;
        }
    } else {
        info!("no mode override");
    }

    if board.board_hal.get_config().hardware.board == Initial
        && board.board_hal.get_config().network.ssid.is_none()
    {
        info!("No wifi configured, starting initial config mode");

        let stack = board.board_hal.get_esp().wifi_ap(spawner).await?;

        let reboot_now = Arc::new(AtomicBool::new(false));
        println!("starting webserver");

        spawner.spawn(http_server(reboot_now.clone(), stack)?);
        wait_infinity(board, WaitType::MissingConfig, reboot_now.clone(), UTC).await;
    }

    let mut stack: OptionLock<Stack> = OptionLock::empty();
    let network_mode = if board.board_hal.get_config().network.ssid.is_some() {
        try_connect_wifi_sntp_mqtt(&mut board, &mut stack, spawner).await
    } else {
        info!("No wifi configured");
        //the current sensors require this amount to stabilize, in the case of Wi-Fi this is already handled due to connect timings;
        Timer::after_millis(100).await;
        NetworkMode::Offline
    };

    if matches!(network_mode, NetworkMode::Offline) && to_config {
        info!("Could not connect to station and config mode forced, switching to ap mode!");

        let res = {
            let esp = board.board_hal.get_esp();
            esp.wifi_ap(spawner).await
        };
        match res {
            Ok(ap_stack) => {
                stack.replace(ap_stack);
                info!("Started ap, continuing")
            }
            Err(err) => info!("Could not start config override ap mode due to {err}"),
        }
    }

    let tz = &board.board_hal.get_config().timezone;
    let timezone = match tz {
        Some(tz_str) => tz_str.parse::<Tz>().unwrap_or_else(|_| {
            info!("Invalid timezone '{tz_str}', falling back to UTC");
            UTC
        }),
        None => UTC, // Fallback to UTC if no timezone is set
    };

    let timezone_time = cur.with_timezone(&timezone);
    info!(
        "Running logic at utc {} and {} {}",
        cur,
        timezone.name(),
        timezone_time
    );

    if let NetworkMode::Wifi { ref ip_address, .. } = network_mode {
        publish_firmware_info(&mut board, version, ip_address, &timezone_time.to_rfc3339()).await;
        publish_battery_state(&mut board).await.unwrap_or_else(|e| {
            error!("Error publishing battery state {e}");
        });
        let _ = publish_mppt_state(&mut board).await;
    }

    log(
        LogMessage::StartupInfo,
        matches!(network_mode, NetworkMode::Wifi { .. }) as u32,
        matches!(
            network_mode,
            NetworkMode::Wifi {
                sntp: SntpMode::Sync { .. },
                ..
            }
        ) as u32,
        matches!(network_mode, NetworkMode::Wifi { mqtt: true, .. })
            .to_string()
            .as_str(),
        "",
    );

    if to_config {
        //check if client or ap mode and init Wi-Fi
        info!("executing config mode override");
        //config upload will trigger reboot!
        let reboot_now = Arc::new(AtomicBool::new(false));
        let stack_val = stack.take();
        if let Some(s) = stack_val {
            spawner.spawn(http_server(reboot_now.clone(), s)?);
        } else {
            bail!("Network stack missing, hard abort")
        }
        wait_infinity(board, WaitType::ConfigButton, reboot_now.clone(), timezone).await;
    } else {
        log(LogMessage::NormalRun, 0, 0, "", "");
    }

    let dry_run = MQTT_STAY_ALIVE.load(Ordering::Relaxed);

    let tank_state = determine_tank_state(&mut board).await;

    if tank_state.is_enabled() {
        if let Some(err) = tank_state.got_error(&board.board_hal.get_config().tank) {
            match err {
                TankError::SensorDisabled => { /* unreachable */ }
                TankError::SensorMissing(raw_value_mv) => log(
                    LogMessage::TankSensorMissing,
                    raw_value_mv as u32,
                    0,
                    "",
                    "",
                ),
                TankError::SensorValueError { value, min, max } => log(
                    LogMessage::TankSensorValueRangeError,
                    min as u32,
                    max as u32,
                    &format!("{value}"),
                    "",
                ),
                TankError::BoardError(err) => {
                    log(LogMessage::TankSensorBoardError, 0, 0, "", &err.to_string())
                }
            }
            // disabled cannot trigger this because of wrapping if is_enabled
            board.board_hal.general_fault(true).await;
        } else if tank_state
            .warn_level(&board.board_hal.get_config().tank)
            .is_ok_and(|warn| warn)
        {
            log(LogMessage::TankWaterLevelLow, 0, 0, "", "");
            board.board_hal.general_fault(true).await;
        }
    }

    let mut water_frozen = false;
    let water_temp: FatResult<f32> = match board.board_hal.get_tank_sensor() {
        Ok(sensor) => sensor.water_temperature_c().await,
        Err(e) => Err(e),
    };

    if let Ok(res) = water_temp {
        if res < WATER_FROZEN_THRESH {
            water_frozen = true;
        }
    }
    info!("Water temp is {}", water_temp.as_ref().unwrap_or(&0.));

    publish_tank_state(&mut board, &tank_state, water_temp)
        .await
        .unwrap_or_else(|e| {
            error!("Error publishing tank state {e}");
        });

    let moisture = board.board_hal.measure_moisture_hz().await?;

    let mut plantstate: [PlantState; PLANT_COUNT] = [
        PlantState::interpret_raw_values(moisture, 0, &mut board).await,
        PlantState::interpret_raw_values(moisture, 1, &mut board).await,
        PlantState::interpret_raw_values(moisture, 2, &mut board).await,
        PlantState::interpret_raw_values(moisture, 3, &mut board).await,
        PlantState::interpret_raw_values(moisture, 4, &mut board).await,
        PlantState::interpret_raw_values(moisture, 5, &mut board).await,
        PlantState::interpret_raw_values(moisture, 6, &mut board).await,
        PlantState::interpret_raw_values(moisture, 7, &mut board).await,
    ];

    publish_plant_states(&mut board, &timezone_time.clone(), &plantstate)
        .await
        .unwrap_or_else(|e| {
            error!("Error publishing plant states {e}");
        });

    let pump_required = plantstate
        .iter()
        .zip(&board.board_hal.get_config().plants)
        .any(|(it, conf)| it.needs_to_be_watered(conf, &timezone_time))
        && !water_frozen;
    if pump_required {
        log(LogMessage::EnableMain, dry_run as u32, 0, "", "");
        let mut overcurrent_results: [Option<u16>; PLANT_COUNT] = [None; PLANT_COUNT];
        for (plant_id, (state, plant_config)) in plantstate
            .iter()
            .zip(&board.board_hal.get_config().plants.clone())
            .enumerate()
        {
            if state.needs_to_be_watered(plant_config, &timezone_time) {
                let pump_count = board.board_hal.get_esp().consecutive_pump_count(plant_id) + 1;
                board
                    .board_hal
                    .get_esp()
                    .store_consecutive_pump_count(plant_id, pump_count);

                let pump_ineffective = pump_count > plant_config.max_consecutive_pump_count as u32;
                if pump_ineffective {
                    log(
                        LogMessage::ConsecutivePumpCountLimit,
                        pump_count,
                        plant_config.max_consecutive_pump_count as u32,
                        &(plant_id + 1).to_string(),
                        "",
                    );
                    board.board_hal.fault(plant_id, true).await?;
                }
                log(
                    LogMessage::PumpPlant,
                    (plant_id + 1) as u32,
                    plant_config.pump_time_s as u32,
                    &dry_run.to_string(),
                    "",
                );
                board
                    .board_hal
                    .get_esp()
                    .store_last_pump_time(plant_id, cur);
                board.board_hal.get_esp().last_pump_time(plant_id);
                //state.active = true;

                pump_info(
                    &mut board,
                    plant_id,
                    true,
                    pump_ineffective,
                    0,
                    0,
                    0,
                    String::new(),
                    0,
                    0.0,
                )
                .await;

                let result = do_secure_pump(&mut board, plant_id, plant_config, dry_run).await;
                match result {
                    Ok(state) => {
                        overcurrent_results[plant_id] = state.overcurrent_ma;
                        pump_info(
                            &mut board,
                            plant_id,
                            false,
                            pump_ineffective,
                            state.median_current_ma,
                            state.max_current_ma,
                            state.min_current_ma,
                            state.error,
                            state.flow_value_count,
                            state.flow_value_ml,
                        )
                        .await;
                    }
                    Err(err) => {
                        pump_info(
                            &mut board,
                            plant_id,
                            false,
                            pump_ineffective,
                            0,
                            0,
                            0,
                            format!("{err:?}"),
                            0,
                            0.0,
                        )
                        .await;
                    }
                }
                //stop pump regardless of prior result//todo refactor to inner?
                board.board_hal.pump(plant_id, false).await?;
            } else if !state.pump_in_timeout(plant_config, &timezone_time) {
                // plant does not need to be watered and is not in timeout
                // -> reset consecutive pump count
                board
                    .board_hal
                    .get_esp()
                    .store_consecutive_pump_count(plant_id, 0);
            }
        }
        for (plant_id, overcurrent) in overcurrent_results.iter().enumerate() {
            if let Some(current_ma) = *overcurrent {
                plantstate[plant_id].pump.overcurrent_error = Some(current_ma);
            }
        }
        publish_plant_states(&mut board, &timezone_time.clone(), &plantstate)
            .await
            .unwrap_or_else(|e| {
                error!("Error publishing plant states after pumping {e}");
            });
    } else {
        // Pump corrosion protection: pulses each pump once a week for 2s around midday.
        let last_check_day = board
            .board_hal
            .get_esp()
            .get_last_corrosion_protection_check_day();
        if board
            .board_hal
            .get_config()
            .hardware
            .pump_corrosion_protection
        {
            let current_day = timezone_time.weekday().number_from_monday() as i8;
            let current_hour = timezone_time.hour();

            // Monday (1) and around midday (11-13)
            if current_day == 1 && (11..14).contains(&current_hour) {
                if last_check_day != current_day {
                    info!("Running pump corrosion protection");
                    for plant_id in 0..PLANT_COUNT {
                        let mut plant_config =
                            board.board_hal.get_config().plants[plant_id].clone();
                        plant_config.pump_time_s = 2;
                        plant_config.pump_limit_ml = 1000; // high limit to ensure it runs for 2s

                        log(
                            LogMessage::PumpPlant,
                            (plant_id + 1) as u32,
                            2,
                            "corrosion_prot",
                            "",
                        );
                        let _ = do_secure_pump(&mut board, plant_id, &plant_config, dry_run).await;
                        let _ = board.board_hal.pump(plant_id, false).await;
                    }
                    board
                        .board_hal
                        .get_esp()
                        .set_last_corrosion_protection_check_day(current_day);
                }
            } else if last_check_day != current_day && current_day != 1 {
                // Reset check day if it's a different day (and not Monday), so it can trigger again next week
                board
                    .board_hal
                    .get_esp()
                    .set_last_corrosion_protection_check_day(-1);
            }
        }
    }

    info!("state of charg");
    let is_day = board.board_hal.is_day();
    let battery_state = board
        .board_hal
        .get_battery_monitor()
        .get_state()
        .await
        .unwrap_or(BatteryState::Unknown);
    info!("Battery state is {battery_state:?}");

    let mut light_state = LightState {
        enabled: board.board_hal.get_config().night_lamp.enabled,
        ..Default::default()
    };
    if light_state.enabled {
        light_state.is_day = is_day;
        light_state.out_of_work_hour = !in_time_range(
            &timezone_time,
            board
                .board_hal
                .get_config()
                .night_lamp
                .night_lamp_hour_start,
            board.board_hal.get_config().night_lamp.night_lamp_hour_end,
        );

        match battery_state {
            BatteryState::Unknown => {
                light_state.battery_low = false;
            }
            BatteryState::Info(data) => {
                if data.state_of_charge < board.board_hal.get_config().night_lamp.low_soc_cutoff {
                    board.board_hal.get_esp().set_low_voltage_in_cycle();
                    info!("Set low voltage in cycle");
                }
                if data.state_of_charge > board.board_hal.get_config().night_lamp.low_soc_restore {
                    board.board_hal.get_esp().clear_low_voltage_in_cycle();
                    info!("Clear low voltage in cycle");
                }
            }
        }

        light_state.battery_low = board.board_hal.get_esp().low_voltage_in_cycle();

        if !light_state.out_of_work_hour {
            if board
                .board_hal
                .get_config()
                .night_lamp
                .night_lamp_only_when_dark
            {
                if !light_state.is_day {
                    if light_state.battery_low {
                        board.board_hal.light(false).await?;
                    } else {
                        light_state.active = true;
                        board.board_hal.light(true).await?;
                    }
                }
            } else if light_state.battery_low {
                board.board_hal.light(false).await?;
            } else {
                light_state.active = true;
                board.board_hal.light(true).await?;
            }
        } else {
            light_state.active = false;
            board.board_hal.light(false).await?;
        }

        info!("Lightstate is {light_state:?}");
    }

    match &serde_json::to_string(&light_state) {
        Ok(state) => {
            let _ = board
                .board_hal
                .get_esp()
                .mqtt_publish("/light", state)
                .await;
        }
        Err(err) => {
            info!("Error publishing lightstate {err}");
        }
    };

    let deep_sleep_duration_minutes: u32 =
        // if battery soc is unknown assume battery has enough change
        if matches!(battery_state, BatteryState::Info(data) if data.state_of_charge < 10) {
            let _ = board
                .board_hal
                .get_esp()
                .mqtt_publish("/deepsleep", "low Volt 12h").await;
            12 * 60
        } else if is_day {
            let _ = board
                .board_hal
                .get_esp()
                .mqtt_publish("/deepsleep", "normal 20m").await;
            20
        } else {
            let _ = board
                .board_hal
                .get_esp()
                .mqtt_publish("/deepsleep", "night 1h").await;
            60
        };

    let _ = board
        .board_hal
        .get_esp()
        .mqtt_publish("/state", "sleep")
        .await;
    info!("Go to sleep for {deep_sleep_duration_minutes} minutes");

    //determine next event
    //is light out of work trigger soon?
    //is battery low ??
    //is deep sleep

    let stay_alive = MQTT_STAY_ALIVE.load(Ordering::Relaxed);
    info!("Check stay alive, current state is {stay_alive}");

    if stay_alive {
        let reboot_now = Arc::new(AtomicBool::new(false));
        if let Some(s) = stack.take() {
            spawner.spawn(http_server(reboot_now.clone(), s)?);
            wait_infinity(board, WaitType::MqttConfig, reboot_now.clone(), timezone).await;
        } else {
            bail!("Network Stack missing, hard abort");
        }
    } else {
        //TODO wait for all mqtt publishes?
        log(
            LogMessage::DeepSleep,
            deep_sleep_duration_minutes,
            0,
            "",
            "",
        );
        Timer::after_millis(5000).await;

        board.board_hal.get_esp().set_restart_to_conf(false);
        board
            .board_hal
            .deep_sleep_ms(1000 * 60 * deep_sleep_duration_minutes as u64)
            .await;
    }
}

pub async fn do_secure_pump(
    board: &mut MutexGuard<'_, CriticalSectionRawMutex, HAL<'_>>,
    plant_id: usize,
    plant_config: &PlantConfig,
    dry_run: bool,
) -> FatResult<PumpResult> {
    const STARTUP_IGNORE_MS: u32 = 500;
    const STARTUP_ABORT_CURRENT_MA: u16 = 1500;

    let steps_in_50ms = plant_config.pump_time_s as usize * 20;

    let mut current_collector = vec![0_u16; steps_in_50ms];
    let mut flow_collector = vec![0_u32; steps_in_50ms];
    let mut error = String::new();
    let mut first_error = true;
    let mut pump_time_ms: u32 = 0;
    let mut overcurrent_ma: Option<u16> = None;

    if !dry_run {
        // Run fertilizer pump first if configured and not in cooldown
        if plant_config.fertilizer_s > 0 {
            let current_time = board.board_hal.get_time().await;
            let last_fertilizer = board.board_hal.get_esp().last_fertilizer_time(plant_id);
            let elapsed_minutes = (current_time.timestamp() - last_fertilizer) / 60;

            if elapsed_minutes >= plant_config.fertilizer_cooldown_min as i64 {
                info!(
                    "Starting fertilizer pump for {} seconds (last fertilizer was {} minutes ago)",
                    plant_config.fertilizer_s, elapsed_minutes
                );
                log(
                    LogMessage::FertilizerApplied,
                    plant_config.fertilizer_s as u32,
                    (plant_id + 1) as u32,
                    &elapsed_minutes.to_string(),
                    "",
                );
                board.board_hal.fertilizer_pump(true).await?;
                Timer::after_millis(plant_config.fertilizer_s as u64 * 1000).await;
                board.board_hal.fertilizer_pump(false).await?;
                info!("Fertilizer pump stopped");

                // Store the current time as last fertilizer time
                board
                    .board_hal
                    .get_esp()
                    .store_last_fertilizer_time(plant_id, current_time);
            } else {
                let remaining_minutes =
                    plant_config.fertilizer_cooldown_min as i64 - elapsed_minutes;
                info!(
                    "Skipping fertilizer (cooldown: {} minutes remaining)",
                    remaining_minutes
                );
            }
        }

        board.board_hal.get_tank_sensor()?.reset_flow_meter();
        board.board_hal.get_tank_sensor()?.start_flow_meter();
        board.board_hal.pump(plant_id, true).await?;

        for step in 0..steps_in_50ms {
            let step_start = Instant::now();
            let flow_value = board.board_hal.get_tank_sensor()?.get_full_flow_count();
            flow_collector[step] = flow_value;
            let flow_value_ml = flow_value as f32 * board.board_hal.get_config().tank.ml_per_pulse;

            info!(
                "Flow value is {} ml, limit is {} ml raw sensor {}",
                flow_value_ml, plant_config.pump_limit_ml, flow_value
            );
            if flow_value_ml > plant_config.pump_limit_ml as f32 {
                info!("Flow value is reached, stopping");
                break;
            }

            let current = board.board_hal.pump_current(plant_id).await;
            match current {
                Ok(current) => {
                    let current_ma = current.as_milliamperes() as u16;
                    current_collector[step] = current_ma;
                    let high_current = current_ma > plant_config.max_pump_current_ma;
                    if pump_time_ms < STARTUP_IGNORE_MS
                        && high_current
                        && current_ma > STARTUP_ABORT_CURRENT_MA
                    {
                        let err_msg = format!("OverCurrent startup: {}mA", current_ma);
                        log(
                            LogMessage::PumpOverCurrent,
                            plant_id as u32 + 1,
                            current_ma as u32,
                            plant_config.max_pump_current_ma.to_string().as_str(),
                            step.to_string().as_str(),
                        );
                        overcurrent_ma = Some(current_ma);
                        error = err_msg;
                    } else if high_current && first_error {
                        let err_msg = format!("OverCurrent: {}mA", current_ma);
                        log(
                            LogMessage::PumpOverCurrent,
                            plant_id as u32 + 1,
                            current_ma as u32,
                            plant_config.max_pump_current_ma.to_string().as_str(),
                            step.to_string().as_str(),
                        );
                        overcurrent_ma = Some(current_ma);
                        board.board_hal.general_fault(true).await;
                        board.board_hal.fault(plant_id, true).await?;
                        if !plant_config.ignore_current_error {
                            error = err_msg;
                            break;
                        }
                        first_error = false;
                    }
                    let low_current = current_ma < plant_config.min_pump_current_ma;
                    if low_current && first_error {
                        let err_msg = format!("OpenLoop: {}mA", current_ma);
                        log(
                            LogMessage::PumpOpenLoopCurrent,
                            plant_id as u32 + 1,
                            current_ma as u32,
                            plant_config.min_pump_current_ma.to_string().as_str(),
                            step.to_string().as_str(),
                        );
                        board.board_hal.general_fault(true).await;
                        board.board_hal.fault(plant_id, true).await?;
                        if !plant_config.ignore_current_error {
                            error = err_msg;
                            break;
                        }
                        first_error = false;
                    }
                }
                Err(err) => {
                    if !plant_config.ignore_current_error {
                        info!("Error getting pump current: {err}");
                        let err_msg = format!("MissingSensor: {err:?}");
                        log(
                            LogMessage::PumpMissingSensorCurrent,
                            plant_id as u32,
                            0,
                            "",
                            "",
                        );
                        error = err_msg;
                        break;
                    } else {
                        error!("Error getting pump current: {err}");
                    }
                }
            }

            // Keep the loop period as close to 50ms (including sensor read + processing time) as possible.
            // Always sleep at least 1ms to avoid a fully busy loop when we overrun.
            let elapsed = step_start.elapsed();
            let target = Duration::from_millis(50);
            let sleep_time = match target.checked_sub(elapsed) {
                Some(remaining) => {
                    if remaining < Duration::from_millis(1) {
                        Duration::from_millis(1)
                    } else {
                        remaining
                    }
                }
                None => Duration::from_millis(1),
            };
            hal::PlantHal::feed_watchdog();
            Timer::after(sleep_time).await;
            pump_time_ms += 50;
        }
    } else {
        //noticable dummy value
        pump_time_ms = 1337;
    }
    board.board_hal.get_tank_sensor()?.stop_flow_meter();
    let final_flow_value = board.board_hal.get_tank_sensor()?.get_full_flow_count();
    let flow_value_ml = final_flow_value as f32 * board.board_hal.get_config().tank.ml_per_pulse;
    info!("Final flow value is {final_flow_value} with {flow_value_ml} ml");
    current_collector.sort();
    Ok(PumpResult {
        median_current_ma: current_collector[current_collector.len() / 2],
        max_current_ma: current_collector[current_collector.len() - 1],
        min_current_ma: current_collector[0],
        flow_value_ml,
        flow_value_count: final_flow_value,
        pump_time_s: (pump_time_ms / 1000) as u16,
        error,
        overcurrent_ma,
    })
}

async fn update_charge_indicator(
    board: &mut MutexGuard<'static, CriticalSectionRawMutex, HAL<'static>>,
) -> FatResult<()> {
    //FIXME add config and code to allow power supply mode, in this case this is a nop
    //we have mppt controller, ask it for charging current
    let current = board.board_hal.get_mptt_current().await?;
    board
        .board_hal
        .set_charge_indicator(current.as_milliamperes() > 20_f64)
        .await?;
    Ok(())
}

async fn publish_tank_state(
    board: &mut MutexGuard<'_, CriticalSectionRawMutex, HAL<'static>>,
    tank_state: &TankState,
    water_temp: FatResult<f32>,
) -> FatResult<()> {
    let state = serde_json::to_string(
        &tank_state.as_mqtt_info(&board.board_hal.get_config().tank, &water_temp),
    )?;
    board
        .board_hal
        .get_esp()
        .mqtt_publish("/water", &state)
        .await;
    Ok(())
}

async fn publish_plant_states(
    board: &mut MutexGuard<'_, CriticalSectionRawMutex, HAL<'static>>,
    timezone_time: &DateTime<Tz>,
    plantstate: &[PlantState; 8],
) -> FatResult<()> {
    for (plant_id, (plant_state, plant_conf)) in plantstate
        .iter()
        .zip(&board.board_hal.get_config().plants.clone())
        .enumerate()
    {
        let state = serde_json::to_string(&plant_state.to_mqtt_info(plant_conf, timezone_time))?;
        let plant_topic = format!("/plant{}", plant_id + 1);
        let _ = board
            .board_hal
            .get_esp()
            .mqtt_publish(&plant_topic, &state)
            .await;
    }
    Ok(())
}

async fn publish_firmware_info(
    board: &mut MutexGuard<'_, CriticalSectionRawMutex, HAL<'static>>,
    version: VersionInfo,
    ip_address: &str,
    timezone_time: &str,
) {
    let esp = board.board_hal.get_esp();
    esp.mqtt_publish("/firmware/address", ip_address).await;
    esp.mqtt_publish("/firmware/state", format!("{:?}", &version).as_str())
        .await;
    esp.mqtt_publish("/firmware/last_online", timezone_time)
        .await;
    esp.mqtt_publish("/state", "online").await;
}
macro_rules! mk_static {
    ($t:ty,$val:expr) => {{
        static STATIC_CELL: static_cell::StaticCell<$t> = static_cell::StaticCell::new();
        #[deny(unused_attributes)]
        let x = STATIC_CELL.uninit().write($val);
        x
    }};
}
async fn try_connect_wifi_sntp_mqtt(
    board: &mut MutexGuard<'static, CriticalSectionRawMutex, HAL<'static>>,
    stack_store: &mut OptionLock<Stack<'static>>,
    spawner: Spawner,
) -> NetworkMode {
    let nw_conf = &board.board_hal.get_config().network.clone();
    match board.board_hal.get_esp().wifi(nw_conf, spawner).await {
        Ok(stack) => {
            stack_store.replace(stack);

            let sntp_mode: SntpMode = match board.board_hal.get_esp().sntp(1000 * 10, stack).await {
                Ok(new_time) => {
                    info!("Using time from sntp {}", new_time.to_rfc3339());
                    let _ = board
                        .board_hal
                        .get_rtc_module()
                        .set_rtc_time(&new_time)
                        .await;
                    SntpMode::Sync { current: new_time }
                }
                Err(err) => {
                    warn!("sntp error: {err}");
                    board.board_hal.general_fault(true).await;
                    SntpMode::Offline
                }
            };

            let mqtt_connected = if board.board_hal.get_config().network.mqtt_url.is_some() {
                let nw_config = board.board_hal.get_config().network.clone();
                let nw_config = mk_static!(NetworkConfig, nw_config);
                match board
                    .board_hal
                    .get_esp()
                    .mqtt(nw_config, stack, spawner)
                    .await
                {
                    Ok(_) => {
                        info!("Mqtt connection ready");
                        true
                    }
                    Err(err) => {
                        warn!("Could not connect mqtt due to {err}");
                        false
                    }
                }
            } else {
                false
            };

            let ip = match stack.config_v4() {
                Some(config) => config.address.address().to_string(),
                None => match stack.config_v6() {
                    Some(config) => config.address.address().to_string(),
                    None => String::from("No IP"),
                },
            };
            NetworkMode::Wifi {
                sntp: sntp_mode,
                mqtt: mqtt_connected,
                ip_address: ip,
            }
        }
        Err(err) => {
            info!("Offline mode due to {err}");
            board.board_hal.general_fault(true).await;
            NetworkMode::Offline
        }
    }
}

async fn pump_info(
    board: &mut MutexGuard<'_, CriticalSectionRawMutex, HAL<'static>>,
    plant_id: usize,
    pump_active: bool,
    pump_ineffective: bool,
    median_current_ma: u16,
    max_current_ma: u16,
    min_current_ma: u16,
    error: String,
    flow_raw: u32,
    flow_ml: f32,
) {
    let pump_info = PumpInfo {
        enabled: pump_active,
        pump_ineffective,
        median_current_ma,
        max_current_ma,
        min_current_ma,
        error,
        flow_raw,
        flow_ml,
    };
    let pump_topic = format!("/pump{}", plant_id + 1);

    match serde_json::to_string(&pump_info) {
        Ok(state) => {
            board
                .board_hal
                .get_esp()
                .mqtt_publish(&pump_topic, &state)
                .await;
        }
        Err(err) => {
            warn!("Error publishing pump state {err}");
        }
    };
}

async fn publish_mppt_state(
    board: &mut MutexGuard<'_, CriticalSectionRawMutex, HAL<'static>>,
) -> FatResult<()> {
    let current = board.board_hal.get_mptt_current().await?;
    let voltage = board.board_hal.get_mptt_voltage().await?;
    let solar_state = Solar {
        current_ma: current.as_milliamperes() as u32,
        voltage_ma: voltage.as_millivolts() as u32,
    };
    if let Ok(serialized_solar_state_bytes) = serde_json::to_string(&solar_state) {
        board
            .board_hal
            .get_esp()
            .mqtt_publish("/mppt", &serialized_solar_state_bytes)
            .await;
    }
    Ok(())
}

async fn publish_battery_state(
    board: &mut MutexGuard<'_, CriticalSectionRawMutex, HAL<'static>>,
) -> FatResult<()> {
    let state = board.board_hal.get_battery_monitor().get_state().await;
    let value = match state {
        Ok(state) => {
            let json = serde_json::to_string(&state)?.to_owned();
            json.to_owned()
        }
        Err(_) => "error".to_owned(),
    };
    {
        let _ = board
            .board_hal
            .get_esp()
            .mqtt_publish("/battery", &value)
            .await;
    }
    Ok(())
}

async fn wait_infinity(
    board: MutexGuard<'_, CriticalSectionRawMutex, HAL<'static>>,
    wait_type: WaitType,
    reboot_now: Arc<AtomicBool>,
    timezone: Tz,
) -> ! {
    //since we force to have the lock when entering, we can release it to ensure the caller does not forget to dispose of it
    drop(board);

    let delay = wait_type.blink_pattern();
    let mut led_count = 8;
    let mut pattern_step = 0;
    let serial_config_receive = AtomicBool::new(false);
    let mut suppress_further_mppt_error = false;
    let mut last_mqtt_update: Option<Instant> = None;

    // Long-press exit (for webserver config modes): hold boot button for 5 seconds.
    let mut exit_hold_started: Option<Instant> = None;
    let exit_hold_duration = Duration::from_secs(5);
    let mut exit_hold_blink = false;
    loop {
        // While in config webserver mode, allow exiting via long-press.
        if matches!(wait_type, WaitType::MissingConfig | WaitType::ConfigButton) {
            let mut board = BOARD_ACCESS.get().await.lock().await;
            let pressed = board.board_hal.get_esp().mode_override_pressed();

            match (pressed, exit_hold_started) {
                (true, None) => {
                    exit_hold_started = Some(Instant::now());
                    PROGRESS_ACTIVE.store(true, Ordering::Relaxed);
                }
                (false, Some(_)) => {
                    exit_hold_started = None;
                    // Clear any interim hold display.
                    board.board_hal.clear_progress().await;
                }
                _ => {}
            }

            if let Some(started) = exit_hold_started {
                let elapsed = Instant::now() - started;
                // Visible countdown: fill LEDs progressively during the hold.
                // Also toggle general fault LED to match the "enter config" visibility.
                exit_hold_blink = !exit_hold_blink;

                let progress = core::cmp::min(elapsed, exit_hold_duration);
                let lit = ((progress.as_millis() * 8) / exit_hold_duration.as_millis())
                    .saturating_add(1)
                    .min(8) as usize;

                for i in 0..8 {
                    let _ = board.board_hal.fault(i, i < lit).await;
                }
                board.board_hal.general_fault(exit_hold_blink).await;

                if elapsed >= exit_hold_duration {
                    info!("Exiting config mode due to 5s button hold");
                    board.board_hal.get_esp().set_restart_to_conf(false);
                    // ensure clean http answer / visible confirmation
                    Timer::after_millis(500).await;
                    board.board_hal.deep_sleep_ms(0).await;
                }

                // Short tick while holding so the pattern updates smoothly.
                drop(board);
                Timer::after_millis(100).await;
                continue;
            }
            // Release lock and continue with normal wait blinking.
            drop(board);
        }

        {
            let mut board = BOARD_ACCESS.get().await.lock().await;
            match update_charge_indicator(&mut board).await {
                Ok(_) => {}
                Err(error) => {
                    if !suppress_further_mppt_error {
                        error!("Error updating charge indicator: {error}");
                        suppress_further_mppt_error = true;
                    }
                }
            };

            match handle_serial_config(&mut board, &serial_config_receive, &reboot_now).await {
                Ok(_) => {}
                Err(e) => {
                    error!("Error handling serial config: {e}");
                }
            }

            // MQTT updates in config mode
            let now = Instant::now();
            if last_mqtt_update.is_none()
                || now.duration_since(last_mqtt_update.unwrap_or(Instant::from_secs(0)))
                    >= Duration::from_secs(60)
            {
                let cur = board.board_hal.get_time().await;
                let timezone_time = cur.with_timezone(&timezone);

                let esp = board.board_hal.get_esp();
                esp.mqtt_publish("/state", "config").await;
                esp.mqtt_publish("/firmware/last_online", &timezone_time.to_rfc3339())
                    .await;
                last_mqtt_update = Some(now);
            }

            // Skip default blink code when a progress display is active
            if !PROGRESS_ACTIVE.load(Ordering::Relaxed) {
                match wait_type {
                    WaitType::MissingConfig => {
                        // Keep existing behavior: circular filling pattern
                        led_count %= 8;
                        led_count += 1;
                        for i in 0..8 {
                            let _ = board.board_hal.fault(i, i < led_count).await;
                        }
                    }
                    WaitType::ConfigButton => {
                        // Alternating pattern: 1010 1010 -> 0101 0101
                        pattern_step = (pattern_step + 1) % 2;
                        for i in 0..8 {
                            let _ = board.board_hal.fault(i, (i + pattern_step) % 2 == 0).await;
                        }
                    }
                    WaitType::MqttConfig => {
                        // Moving dot pattern
                        pattern_step = (pattern_step + 1) % 8;
                        for i in 0..8 {
                            let _ = board.board_hal.fault(i, i == pattern_step).await;
                        }
                    }
                }
                board.board_hal.general_fault(true).await;
            }
        }

        Timer::after_millis(delay).await;
        {
            let mut board = BOARD_ACCESS.get().await.lock().await;

            // Skip clearing LEDs when progress is active to avoid interrupting the progress display
            if !PROGRESS_ACTIVE.load(Ordering::Relaxed) {
                board.board_hal.general_fault(false).await;

                // Clear all LEDs
                for i in 0..8 {
                    let _ = board.board_hal.fault(i, false).await;
                }
            }
        }

        Timer::after_millis(delay).await;

        hal::PlantHal::feed_watchdog();

        if wait_type == WaitType::MqttConfig && !MQTT_STAY_ALIVE.load(Ordering::Relaxed) {
            reboot_now.store(true, Ordering::Relaxed);
        }
        if reboot_now.load(Ordering::Relaxed) {
            info!("Rebooting now");
            //ensure clean http answer
            Timer::after_millis(500).await;
            BOARD_ACCESS
                .get()
                .await
                .lock()
                .await
                .board_hal
                .deep_sleep_ms(0)
                .await;
        }
    }
}

async fn handle_serial_config(
    board: &mut MutexGuard<'_, CriticalSectionRawMutex, HAL<'_>>,
    serial_config_receive: &AtomicBool,
    reboot_now: &AtomicBool,
) -> FatResult<()> {
    match board.board_hal.get_esp().read_serial_line().await {
        Ok(serial_line) => match serial_line {
            None => Ok(()),
            Some(line) => {
                if serial_config_receive.load(Ordering::Relaxed) {
                    let ll = line.as_str();
                    let config: PlantControllerConfig = serde_json::from_str(ll)?;
                    board
                        .board_hal
                        .get_esp()
                        .save_config(Vec::from(ll.as_bytes()))
                        .await?;
                    board.board_hal.set_config(config);
                    serial_config_receive.store(false, Ordering::Relaxed);
                    info!("Config received, rebooting");
                    board.board_hal.get_esp().set_restart_to_conf(false);
                    reboot_now.store(true, Ordering::Relaxed);
                    Ok(())
                } else {
                    if line == "automation:streamconfig" {
                        serial_config_receive.store(true, Ordering::Relaxed);
                        info!("streamconfig:recieving");
                    }
                    Ok(())
                }
            }
        },
        Err(_) => {
            error!("Error reading serial line");
            Ok(())
        }
    }
}

use embassy_time::WithTimeout;
#[allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    // intialize embassy
    crate::log::INTERCEPTOR.init();
    spawner.spawn(log::log_task().unwrap());
    //force init here!
    match BOARD_ACCESS.init(
        PlantHal::create()
            .with_timeout(Duration::from_secs(10))
            .await
            .unwrap()
            .unwrap(),
    ) {
        Ok(_) => {}
        Err(_) => {
            panic!("Could not set hal to static")
        }
    }
    println!("Hal init done, starting logic");
    match safe_main(spawner).await {
        // this should not get triggered, safe_main should not return but go into deep sleep or reboot
        Ok(_) => {
            panic!("Main app finished, but should never do, restarting");
        }
        // if safe_main exists with an error, rollback to a known good ota version
        Err(err) => {
            panic!("Failed main {}", err);
        }
    }
}

pub fn in_time_range(cur: &DateTime<Tz>, start: u8, end: u8) -> bool {
    let current_hour = cur.hour() as u8;
    //eg 10-14
    if start < end {
        current_hour > start && current_hour < end
    } else {
        //eg 20-05
        current_hour > start || current_hour < end
    }
}

async fn get_version(
    board: &mut MutexGuard<'_, CriticalSectionRawMutex, HAL<'static>>,
) -> VersionInfo {
    let branch = env!("VERGEN_GIT_BRANCH").to_owned();
    let hash = &env!("VERGEN_GIT_SHA")[0..8];

    let board = board.board_hal.get_esp();
    let heap = esp_alloc::HEAP.stats();
    VersionInfo {
        git_hash: branch + "@" + hash,
        build_time: env!("VERGEN_BUILD_TIMESTAMP").to_owned(),
        current: format!("{:?}", board.current),
        slot0_state: format!("{:?}", board.slot0_state),
        slot1_state: format!("{:?}", board.slot1_state),
        heap_total: heap.size,
        heap_used: heap.current_usage,
        heap_free: heap.size.saturating_sub(heap.current_usage),
        heap_max_used: heap.max_usage,
    }
}

#[derive(Serialize, Debug)]
struct VersionInfo {
    git_hash: String,
    build_time: String,
    current: String,
    slot0_state: String,
    slot1_state: String,
    heap_total: usize,
    heap_used: usize,
    heap_free: usize,
    heap_max_used: usize,
}
