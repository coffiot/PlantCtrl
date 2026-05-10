use crate::bail;
use crate::config::NetworkConfig;
use crate::fat_error::{ContextExt, FatError, FatResult};
use crate::hal::PlantHal;
use crate::log::{log, LogMessage};
use alloc::string::String;
use alloc::{format, string::ToString, vec::Vec};
use core::sync::atomic::Ordering;
use embassy_executor::Spawner;
use embassy_net::Stack;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_sync::once_lock::OnceLock;
use embassy_time::{Duration, Timer, WithTimeout};
use log::info;
use mcutie::{
    Error, McutieBuilder, McutieReceiver, McutieTask, MqttMessage, PublishDisplay, Publishable,
    QoS, Topic,
};
use portable_atomic::AtomicBool;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, PartialEq, Default)]
pub struct PumpInfo {
    pub enabled: bool,
    pub pump_ineffective: bool,
    pub median_current_ma: u16,
    pub max_current_ma: u16,
    pub min_current_ma: u16,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct Solar {
    pub current_ma: u32,
    pub voltage_ma: u32,
}

static MQTT_CONNECTED_EVENT_RECEIVED: AtomicBool = AtomicBool::new(false);
static MQTT_ROUND_TRIP_RECEIVED: AtomicBool = AtomicBool::new(false);
pub static MQTT_STAY_ALIVE: AtomicBool = AtomicBool::new(false);
static MQTT_BASE_TOPIC: OnceLock<String> = OnceLock::new();
static MQTT_CONFIG_UPDATE_PAYLOAD: Mutex<CriticalSectionRawMutex, Option<String>> = Mutex::new(None);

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
    let config_update_payload_topic = format!("{base_topic}/config/update_payload");
    let config_update_topic = format!("{base_topic}/config/update");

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

    let builder: McutieBuilder<'_, String, PublishDisplay<String, &str>, 4> = builder
        .with_subscriptions([
            Topic::General(round_trip_topic.clone()),
            Topic::General(stay_alive_topic.clone()),
            Topic::General(config_update_payload_topic.clone()),
            Topic::General(config_update_topic.clone()),
        ]);

    let keep_alive = Duration::from_secs(60 * 60 * 2).as_secs() as u16;
    let (receiver, task) = builder.build(keep_alive);

    spawner.spawn(mqtt_incoming_task(
        receiver,
        round_trip_topic.clone(),
        stay_alive_topic.clone(),
        config_update_payload_topic.clone(),
        config_update_topic.clone(),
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
    task: McutieTask<'static, String, PublishDisplay<'static, String, &'static str>, 4>,
) {
    task.run().await;
}

#[embassy_executor::task]
async fn mqtt_incoming_task(
    receiver: McutieReceiver,
    round_trip_topic: String,
    stay_alive_topic: String,
    config_update_payload_topic: String,
    config_update_topic: String,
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
                    } else if subtopic.eq(config_update_payload_topic.as_str()) {
                        let payload_str = String::from_utf8_lossy(&payload[..]).to_string();
                        let mut buffer = MQTT_CONFIG_UPDATE_PAYLOAD.lock().await;
                        *buffer = Some(payload_str);
                        info!("MQTT config update payload received");
                    } else if subtopic.eq(config_update_topic.as_str()) {
                        let update_requested = payload.eq_ignore_ascii_case("true".as_ref())
                            || payload.eq_ignore_ascii_case("1".as_ref());
                        if update_requested {
                            info!("MQTT config update requested");
                            let payload_lock = MQTT_CONFIG_UPDATE_PAYLOAD.lock().await;
                            if let Some(payload_str) = payload_lock.as_ref() {
                                match serde_json::from_str::<crate::config::PlantControllerConfig>(payload_str) {
                                    Ok(config) => {
                                        info!("Deserialized config, applying...");
                                        let board_mutex = crate::BOARD_ACCESS.get().await;
                                        let mut board = board_mutex.lock().await;
                                        if let Err(e) = board.board_hal.get_esp().save_config(payload_str.as_bytes().to_vec()).await {
                                            info!("Error saving config to flash: {}", e);
                                            let _ = publish("/config/update", "false").await;
                                        } else {
                                            board.board_hal.set_config(config);
                                            info!("Config applied, rebooting");
                                            let _ = publish("/config/update", "false").await;
                                            board.board_hal.get_esp().deep_sleep_ms(0);
                                        }
                                    }
                                    Err(e) => {
                                        info!("Error deserializing config: {}", e);
                                        let _ = publish("/config/update", "false").await;
                                    }
                                }
                            } else {
                                info!("No config update payload available");
                                let _ = publish("/config/update", "false").await;
                            }
                        }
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
