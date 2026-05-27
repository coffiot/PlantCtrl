use crate::config::NetworkConfig;
use crate::fat_error::{ContextExt, FatError, FatResult};
use crate::hal::battery::{BatteryError, BatteryInfo, BatteryState};
use crate::hal::{PlantHal, HAL};
use crate::log::{log, LogMessage};
use crate::plant_state::PlantState;
use crate::tank::TankState;
use crate::{bail, VersionInfo};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use chrono::DateTime;
use chrono_tz::Tz;
use core::sync::atomic::Ordering;
use embassy_executor::Spawner;
use embassy_net::Stack;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::MutexGuard;
use embassy_sync::once_lock::OnceLock;
use embassy_time::{Duration, Timer, WithTimeout};
use log::{error, info, warn};
use mcutie::{
    Error, McutieBuilder, McutieReceiver, McutieTask, MqttMessage, PublishDisplay, Publishable,
    QoS, Topic,
};
use portable_atomic::AtomicBool;
use serde::{Deserialize, Serialize};

static MQTT_CONNECTED_EVENT_RECEIVED: AtomicBool = AtomicBool::new(false);
static MQTT_ROUND_TRIP_RECEIVED: AtomicBool = AtomicBool::new(false);
pub static MQTT_STAY_ALIVE: AtomicBool = AtomicBool::new(false);
static MQTT_BASE_TOPIC: OnceLock<String> = OnceLock::new();

pub fn is_stay_alive() -> bool {
    MQTT_STAY_ALIVE.load(Ordering::Relaxed)
}

pub async fn publish(subtopic: &str, message: &str) {
    let online = MQTT_CONNECTED_EVENT_RECEIVED.load(Ordering::Relaxed);
    if !online {
        return;
    }
    let roundtrip_ok = MQTT_ROUND_TRIP_RECEIVED.load(Ordering::Relaxed);
    if !roundtrip_ok {
        info!("MQTT roundtrip not received yet, dropping message");
        return;
    }
    match publish_inner(subtopic, message).await {
        Ok(()) => {}
        Err(err) => {
            info!(
                "Error during mqtt send on topic {subtopic} with message {message:#?} error is {err:?}"
            );
        }
    };
}

async fn publish_inner(subtopic: &str, message: &str) -> FatResult<()> {
    if !subtopic.starts_with("/") {
        bail!("Subtopic without / at start {}", subtopic);
    }
    if subtopic.len() > 192 {
        bail!("Subtopic exceeds 192 chars {}", subtopic);
    }
    let base_topic = MQTT_BASE_TOPIC
        .try_get()
        .context("missing base topic in static!")?;

    let full_topic = format!("{base_topic}{subtopic}");

    loop {
        let result = Topic::General(full_topic.as_str())
            .with_display(message)
            .retain(true)
            .publish()
            .await;
        match result {
            Ok(()) => return Ok(()),
            Err(err) => {
                let retry = match err {
                    Error::IOError => false,
                    Error::TimedOut => true,
                    Error::TooLarge => false,
                    Error::PacketError => false,
                    Error::Invalid => false,
                    Error::Rejected => false,
                };
                if !retry {
                    bail!(
                        "Error during mqtt send on topic {} with message {:#?} error is {:?}",
                        &full_topic,
                        message,
                        err
                    );
                }
                info!(
                    "Retransmit for {} with message {:#?} error is {:?} retrying {}",
                    &full_topic, message, err, retry
                );
                Timer::after(Duration::from_millis(100)).await;
            }
        }
    }
}

use crate::util::mk_static;

pub async fn mqtt_init(
    network_config: &'static NetworkConfig,
    stack: Stack<'static>,
    spawner: Spawner,
) -> FatResult<()> {
    let base_topic = network_config
        .base_topic
        .as_ref()
        .context("missing base topic")?;
    if base_topic.is_empty() {
        bail!("Mqtt base_topic was empty")
    }
    MQTT_BASE_TOPIC
        .init(base_topic.to_string())
        .map_err(|_| FatError::String {
            error: "Error setting basetopic".to_string(),
        })?;

    let mqtt_url = network_config
        .mqtt_url
        .as_ref()
        .context("missing mqtt url")?;
    if mqtt_url.is_empty() {
        bail!("Mqtt url was empty")
    }

    let last_will_topic = format!("{base_topic}/state");
    let round_trip_topic = format!("{base_topic}/internal/roundtrip");
    let stay_alive_topic = format!("{base_topic}/stay_alive");

    let mut builder: McutieBuilder<'_, String, PublishDisplay<String, &str>, 0> =
        McutieBuilder::new(stack, "plant ctrl", mqtt_url);
    if let (Some(mqtt_user), Some(mqtt_password)) = (
        network_config.mqtt_user.as_ref(),
        network_config.mqtt_password.as_ref(),
    ) {
        builder = builder.with_authentication(mqtt_user, mqtt_password);
        info!("With authentification");
    }

    let lwt = Topic::General(last_will_topic);
    let lwt = mk_static!(Topic<String>, lwt);
    let lwt = lwt.with_display("lost").retain(true).qos(QoS::AtLeastOnce);
    builder = builder.with_last_will(lwt);
    //TODO make configurable
    builder = builder.with_device_id("plantctrl");

    let builder: McutieBuilder<'_, String, PublishDisplay<String, &str>, 2> = builder
        .with_subscriptions([
            Topic::General(round_trip_topic.clone()),
            Topic::General(stay_alive_topic.clone()),
        ]);

    let keep_alive = Duration::from_secs(60 * 60 * 2).as_secs() as u16;
    let (receiver, task) = builder.build(keep_alive);

    spawner.spawn(mqtt_incoming_task(
        receiver,
        round_trip_topic.clone(),
        stay_alive_topic.clone(),
    )?);
    spawner.spawn(mqtt_runner(task)?);

    log(LogMessage::StayAlive, 0, 0, "", &stay_alive_topic);

    log(LogMessage::MqttInfo, 0, 0, "", mqtt_url);

    let mqtt_timeout = 15000;
    let res = async {
        while !MQTT_CONNECTED_EVENT_RECEIVED.load(Ordering::Relaxed) {
            PlantHal::feed_watchdog();
            Timer::after(Duration::from_millis(100)).await;
        }
        Ok::<(), FatError>(())
    }
    .with_timeout(Duration::from_millis(mqtt_timeout as u64))
    .await;

    if res.is_err() {
        bail!("Timeout waiting MQTT connect event")
    }

    let _ = Topic::General(round_trip_topic.clone())
        .with_display("online_text")
        .publish()
        .await;

    let res = async {
        while !MQTT_ROUND_TRIP_RECEIVED.load(Ordering::Relaxed) {
            PlantHal::feed_watchdog();
            Timer::after(Duration::from_millis(100)).await;
        }
        Ok::<(), FatError>(())
    }
    .with_timeout(Duration::from_millis(mqtt_timeout as u64))
    .await;

    if res.is_err() {
        MQTT_CONNECTED_EVENT_RECEIVED.store(false, Ordering::Relaxed);
        bail!("Timeout waiting MQTT roundtrip")
    }
    Ok(())
}

#[embassy_executor::task]
async fn mqtt_runner(
    task: McutieTask<'static, String, PublishDisplay<'static, String, &'static str>, 2>,
) {
    task.run().await;
}

#[embassy_executor::task]
async fn mqtt_incoming_task(
    receiver: McutieReceiver,
    round_trip_topic: String,
    stay_alive_topic: String,
) {
    loop {
        let message = receiver.receive().await;
        match message {
            MqttMessage::Connected => {
                info!("Mqtt connected");
                MQTT_CONNECTED_EVENT_RECEIVED.store(true, Ordering::Relaxed);
            }
            MqttMessage::Publish(topic, payload) => match topic {
                Topic::DeviceType(_type_topic) => {}
                Topic::Device(_device_topic) => {}
                Topic::General(topic) => {
                    let subtopic = topic.as_str();

                    if subtopic.eq(round_trip_topic.as_str()) {
                        MQTT_ROUND_TRIP_RECEIVED.store(true, Ordering::Relaxed);
                    } else if subtopic.eq(stay_alive_topic.as_str()) {
                        let value = payload.eq_ignore_ascii_case("true".as_ref())
                            || payload.eq_ignore_ascii_case("1".as_ref());
                        let a = match value {
                            true => 1,
                            false => 0,
                        };
                        log(LogMessage::MqttStayAliveRec, a, 0, "", "");
                        MQTT_STAY_ALIVE.store(value, Ordering::Relaxed);
                    } else {
                        log(LogMessage::UnknownTopic, 0, 0, "", &topic);
                    }
                }
            },
            MqttMessage::Disconnected => {
                MQTT_CONNECTED_EVENT_RECEIVED.store(false, Ordering::Relaxed);
                info!("Mqtt disconnected");
            }
        }
    }
}

pub async fn publish_tank_state(
    board: &mut MutexGuard<'_, CriticalSectionRawMutex, HAL<'static>>,
    tank_state: &TankState,
    water_temp: FatResult<f32>,
) -> FatResult<()> {
    let state = serde_json::to_string(
        &tank_state.as_mqtt_info(&board.board_hal.get_config().tank, &water_temp),
    )?;
    let _ = publish("/water", &state).await;
    Ok(())
}

pub async fn publish_plant_states(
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
        let _ = publish(&plant_topic, &state).await;
    }
    Ok(())
}

pub async fn publish_firmware_info(
    version: VersionInfo,
    ip_address: &str,
    timezone_time: &str,
) {
    publish("/firmware/address", ip_address).await;
    let version = &serde_json::to_string(&version);
    match version {
        Ok(version_str) => publish("/firmware/state", version_str).await,
        Err(e) => error!("Failed to serialize version info: {}", e),
    }
    publish("/firmware/last_online", timezone_time).await;
    publish("/state", "online").await;
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Default)]
///mqtt struct to track pump activities
pub struct PumpInfo {
    pub enabled: bool,
    pub pump_ineffective: bool,
    pub median_current_ma: u16,
    pub max_current_ma: u16,
    pub min_current_ma: u16,
    pub error: String,
    pub flow_raw: u32,
    pub flow_ml: f32,
}

#[allow(clippy::too_many_arguments)]
pub async fn pump_info(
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
            let _ = publish(&pump_topic, &state).await;
        }
        Err(err) => {
            warn!("Error publishing pump state {err}");
        }
    };
}

/// Wi-Fi scan result details for MQTT
#[derive(Serialize, Debug, PartialEq)]
pub struct WifiScanResult {
    pub ssid: String,
    pub bssid: String,
    pub rssi: i32,
    pub channel: u8,
    pub auth_method: String,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct Solar {
    pub current_ma: u32,
    pub voltage_ma: u32,
}

pub async fn publish_mppt_state(
    board: &mut MutexGuard<'_, CriticalSectionRawMutex, HAL<'static>>,
) -> FatResult<()> {
    let current = board.board_hal.get_mptt_current().await?;
    let voltage = board.board_hal.get_mptt_voltage().await?;
    let solar_state = Solar {
        current_ma: current.as_milliamperes() as u32,
        voltage_ma: voltage.as_millivolts() as u32,
    };
    if let Ok(serialized_solar_state_bytes) = serde_json::to_string(&solar_state) {
        let _ = publish("/mppt", &serialized_solar_state_bytes).await;
    }
    Ok(())
}

pub async fn publish_battery_state(
    board: &mut MutexGuard<'_, CriticalSectionRawMutex, HAL<'static>>,
) -> FatResult<()> {
    let telemetry = match board
        .board_hal
        .get_battery_monitor()
        .get_state()
        .await
    {
        Ok(BatteryState::Info(info)) => info,
        Ok(BatteryState::Unknown) => BatteryInfo {
            voltage_mv: None,
            avg_current_ma: None,
            soc_pct: None,
            soh_pct: None,
            temperature_c: None,
            remaining_mah: None,
            design_mah: None,
            error: Some(BatteryError::NoBatteryMonitor),
        },
        Err(e) => BatteryInfo {
            voltage_mv: None,
            avg_current_ma: None,
            soc_pct: None,
            soh_pct: None,
            temperature_c: None,
            remaining_mah: None,
            design_mah: None,
            error: Some(BatteryError::CommunicationError {
                message: alloc::format!("{:?}", e),
            }),
        },
    };
    let json = serde_json::to_string(&telemetry)?; 
    publish("/battery", &json).await;
    Ok(())
}

/// Publish Wi-Fi scan details to MQTT
pub async fn publish_wifi_scan(
    board: &mut MutexGuard<'_, CriticalSectionRawMutex, HAL<'static>>,
) -> FatResult<()> {
    let mut wifi_details = board.board_hal.get_esp().wifi_scan_details().await?;
    
    // Sort by RSSI in descending order (strongest first)
    wifi_details.sort_by(|a, b| b.rssi.cmp(&a.rssi));
    
    // Take only the strongest 10 results
    let wifi_results: Vec<WifiScanResult> = wifi_details
        .iter()
        .take(10)
        .map(|d| WifiScanResult {
            ssid: d.ssid.clone(),
            bssid: d.bssid.clone(),
            rssi: d.rssi,
            channel: d.channel,
            auth_method: d.auth_method.clone(),
        })
        .collect();

    let json = serde_json::to_string(&wifi_results)?;
    publish("/wifi_scan", &json).await;
    Ok(())
}
