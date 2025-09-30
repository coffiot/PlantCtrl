use bincode::{Decode, Encode};

pub(crate) const SENSOR_BASE_ADDRESS: u16 = 1000;
#[derive(Debug, Clone, Copy, Encode, Decode)]
pub(crate) struct RequestMoisture {
    pub(crate) sensor: Sensor,
}

#[derive(Debug, Clone, Copy, Encode, Decode)]
pub(crate) struct ResponseMoisture {
    pub plant: u8,
    pub sensor: Sensor,
    pub hz: u32,
}

#[derive(Debug, Clone, Copy, Encode, Decode, PartialEq, Eq)]
pub(crate) enum Sensor {
    A,
    B,
}
