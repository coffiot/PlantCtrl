use crate::vec;
use alloc::string::ToString;
use alloc::vec::Vec;
use bytemuck::{AnyBitPattern, Contiguous, Pod, Zeroable};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_time::Instant;
use esp_hal::Persistable;
use log::info;
use serde::Serialize;
use strum_macros::IntoStaticStr;
use unit_enum::UnitEnum;
use crate::hal::TIME_ACCESS;

#[esp_hal::ram(rtc_fast, persistent)]
static mut LOG_ARRAY: LogArray = LogArray {
    buffer: [LogEntryInner { timestamp: 0, message_id: 0, a: 0, b: 0, txt_short: [0;TXT_SHORT_LENGTH], txt_long: [0;TXT_LONG_LENGTH] }; 256],
    head: 0,
};
pub static LOG_ACCESS: Mutex<CriticalSectionRawMutex, LogArray> = Mutex::new(unsafe { LOG_ARRAY });

const TXT_SHORT_LENGTH: usize = 8;
const TXT_LONG_LENGTH: usize = 32;


#[derive(Debug, Clone, Copy, AnyBitPattern)]
#[repr(C)]
pub struct LogArray{
    buffer: [LogEntryInner; (u8::MAX_VALUE  as usize) +1],
    head: u8
}

unsafe impl Persistable for LogArray {}
unsafe impl Zeroable for LogEntryInner {}

unsafe impl Pod for LogEntryInner{}

#[derive(Debug, Clone, Copy)]
struct LogEntryInner {
    pub timestamp: u64,
    pub message_id: u16,
    pub a: u32,
    pub b: u32,
    pub txt_short: [u8; TXT_SHORT_LENGTH],
    pub txt_long: [u8; TXT_LONG_LENGTH],
}

#[derive(Serialize)]
pub struct LogEntry {
    pub timestamp: u64,
    pub message_id: u16,
    pub a: u32,
    pub b: u32,
    pub txt_short: alloc::string::String,
    pub txt_long: alloc::string::String,
}

impl From<LogEntryInner> for LogEntry {
    fn from(value: LogEntryInner) -> Self {
        LogEntry{
            timestamp: value.timestamp,
            message_id: value.message_id,
            a: value.a,
            b: value.b,
            txt_short: alloc::string::String::from_utf8_lossy_owned(value.txt_short.to_vec()),
            txt_long: alloc::string::String::from_utf8_lossy_owned(value.txt_long.to_vec()),
        }
    }
}

impl LogArray {
    pub fn get(&mut self) -> Vec<LogEntry> {
        let mut rv: Vec<LogEntry> = Vec::new();
        let mut index = self.head.wrapping_sub(1);
        for _ in 0..self.buffer.len() {
            let entry = self.buffer[index as usize];
            if (entry.message_id as usize) != LogMessage::Empty.ordinal() {
                rv.push(entry.into());
            }
            index = index.wrapping_sub(1);
        }
        rv
    }

    pub async fn log(
        &mut self,
        message_key: LogMessage,
        number_a: u32,
        number_b: u32,
        txt_short: &str,
        txt_long: &str,
    ) {
        let mut txt_short_stack: heapless::String<TXT_SHORT_LENGTH> = heapless::String::new();
        let mut txt_long_stack: heapless::String<TXT_LONG_LENGTH> = heapless::String::new();

        limit_length(txt_short, &mut txt_short_stack);
        limit_length(txt_long, &mut txt_long_stack);

        let time = TIME_ACCESS.get().await.current_time_us()/1000;

        let ordinal = message_key.ordinal() as u16;
        let template: &str = message_key.into();
        let mut template_string = template.to_string();
        template_string = template_string.replace("${number_a}", number_a.to_string().as_str());
        template_string = template_string.replace("${number_b}", number_b.to_string().as_str());
        template_string = template_string.replace("${txt_long}", txt_long);
        template_string = template_string.replace("${txt_short}", txt_short);

        info!("{}", template_string);

        let to_modify = &mut self.buffer[self.head as usize];
        to_modify.timestamp = time;
        to_modify.message_id = ordinal;
        to_modify.a = number_a;
        to_modify.b = number_b;
        to_modify.txt_short.clone_from_slice(&txt_short_stack.as_bytes());
        to_modify.txt_long.clone_from_slice(&txt_long_stack.as_bytes());
        self.head = self.head.wrapping_add(1);
    }
}

fn limit_length<const LIMIT: usize>(input: &str, target: &mut heapless::String<LIMIT>) {
    for char in input.chars() {
        match target.push(char) {
            Ok(_) => {} //continue adding chars
            Err(_) => {
                //clear space for two asci chars
                while target.len() + 2 >= LIMIT {
                    target.pop().unwrap();
                }
                //add .. to shortened strings
                target.push('.').unwrap();
                target.push('.').unwrap();
                return;
            }
        }
    }
    while target.len() < LIMIT {
        target.push(' ').unwrap();
    }
}



#[derive(IntoStaticStr, Serialize, PartialEq, Eq, PartialOrd, Ord, Clone, UnitEnum)]
pub enum LogMessage {
    #[strum(
        serialize = ""
    )]
    Empty,
    #[strum(
        serialize = "Reset due to ${txt_long} requires rtc clear ${number_a} and force config mode ${number_b}"
    )]
    ResetReason,
    #[strum(serialize = "Current restart to conf mode ${number_a}")]
    RestartToConfig,
    #[strum(serialize = "Current low voltage detection is ${number_a}")]
    LowVoltage,
    #[strum(serialize = "Error communicating with battery!! ${txt_long}")]
    BatteryCommunicationError,
    #[strum(serialize = "Tank water level cricial! Refill tank!")]
    TankWaterLevelLow,
    #[strum(serialize = "Tank sensor hardware error: ${txt_long}")]
    TankSensorBoardError,
    #[strum(serialize = "Tank sensor not present, raw voltage measured = ${number_a} mV")]
    TankSensorMissing,
    #[strum(
        serialize = "Tank sensor value out of range, min = ${number_a}%, max = ${number_b}%, value = ${text_short}%"
    )]
    TankSensorValueRangeError,
    #[strum(
        serialize = "raw measure unscaled ${number_a} hz ${number_b}, plant ${txt_short} sensor ${txt_long}"
    )]
    RawMeasure,
    #[strum(serialize = "IP info: ${txt_long}")]
    WifiInfo,
    #[strum(serialize = "Plant:${txt_short} a:${number_a} b:${number_b}")]
    TestSensor,
    #[strum(serialize = "Stay alive topic is ${txt_long}")]
    StayAlive,
    #[strum(serialize = "Connecting mqtt ${txt_short} with id ${txt_long}")]
    MqttInfo,
    #[strum(serialize = "Received stay alive with value ${txt_short}")]
    MqttStayAliveRec,
    #[strum(serialize = "Unknown topic recieved ${txt_long}")]
    UnknownTopic,
    #[strum(serialize = "Partition state is ${txt_long}")]
    PartitionState,
    #[strum(serialize = "Mounted Filesystem free ${number_a} total ${number_b} use ${txt_short}")]
    FilesystemMount,
    #[strum(
        serialize = "Mounting Filesystem, this will format the first time and needs quite some time!"
    )]
    MountingFilesystem,
    #[strum(serialize = "Year inplausible, force config mode")]
    YearInplausibleForceConfig,
    #[strum(serialize = "Going to config mode, due to request from prior run")]
    ConfigModeSoftwareOverride,
    #[strum(serialize = "Going to config mode, due to request via config mode button")]
    ConfigModeButtonOverride,
    #[strum(serialize = "Going to normal mode")]
    NormalRun,
    #[strum(serialize = "Missing normal config, entering config mode ${txt_long}")]
    ConfigModeMissingConfig,
    #[strum(serialize = "startup state wifi ${number_a} sntp ${number_b} mqtt ${txt_short}")]
    StartupInfo,
    #[strum(
        serialize = "Trying to pump for ${number_b}s with pump ${number_a} now dryrun: ${txt_short}"
    )]
    PumpPlant,
    #[strum(serialize = "Enable main power dryrun: ${number_a}")]
    EnableMain,
    #[strum(
        serialize = "Pumped multiple times, but plant is still to try attempt: ${number_a} limit :: ${number_b} plant: ${txt_short}"
    )]
    ConsecutivePumpCountLimit,
    #[strum(
        serialize = "Pump Overcurrent error, pump: ${number_a} tripped overcurrent ${number_b} limit was ${txt_short} @s ${txt_long}"
    )]
    PumpOverCurrent,
    #[strum(
        serialize = "Pump Open loop error, pump: ${number_a} is low,  ${number_b} limit was ${txt_short} @s ${txt_long}"
    )]
    PumpOpenLoopCurrent,
    #[strum(serialize = "Pump Open current sensor required but did not work: ${number_a}")]
    PumpMissingSensorCurrent,
}

#[derive(Serialize)]
pub struct MessageTranslation {
    msg_type: LogMessage,
    message: &'static str,
}

impl From<&LogMessage> for MessageTranslation {
    fn from(value: &LogMessage) -> Self {
        Self {
            msg_type: value.clone(),
            message: value.into(),
        }
    }
}

impl LogMessage {
    pub fn to_log_localisation_config() -> Vec<MessageTranslation> {
        Vec::from_iter((0..LogMessage::len()).map(|i| {
            let msg_type = LogMessage::from_ordinal(i).unwrap();
            (&msg_type).into()
        }))
    }
}
