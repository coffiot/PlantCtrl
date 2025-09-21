use alloc::string::{String, ToString};
use core::convert::Infallible;
use core::fmt;
use embassy_executor::SpawnError;
use embassy_sync::mutex::TryLockError;
use esp_wifi::wifi::WifiError;
use littlefs2_core::PathError;
use onewire::Error;

//All error superconstruct
#[derive(Debug)]
pub enum FatError {
    OneWireError {
        error: Error<Infallible>,
    },
    String {
        error: String,
    },
    LittleFSError {
        error: littlefs2_core::Error,
    },
    PathError {
        error: PathError,
    },
    TryLockError {
        error: TryLockError,
    },
    WifiError {
        error: WifiError,
    },
    SerdeError {
        error: serde_json::Error,
    },
    PreconditionFailed {
        error: String,
    },
    NoBatteryMonitor,
    SpawnError {
        error: SpawnError,
    },
    PartitionError {
        error: esp_bootloader_esp_idf::partitions::Error,
    },
}

pub type FatResult<T> = Result<T, FatError>;

impl fmt::Display for FatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FatError::SpawnError { error } => {
                write!(f, "SpawnError {:?}", error.to_string())
            }
            FatError::OneWireError { error } => write!(f, "OneWireError {:?}", error),
            FatError::String { error } => write!(f, "{}", error),
            FatError::LittleFSError { error } => write!(f, "LittleFSError {:?}", error),
            FatError::PathError { error } => write!(f, "PathError {:?}", error),
            FatError::TryLockError { error } => write!(f, "TryLockError {:?}", error),
            FatError::WifiError { error } => write!(f, "WifiError {:?}", error),
            FatError::SerdeError { error } => write!(f, "SerdeError {:?}", error),
            FatError::PreconditionFailed { error } => write!(f, "PreconditionFailed {:?}", error),
            FatError::PartitionError { error } => {
                write!(f, "PartitionError {:?}", error)
            }
            FatError::NoBatteryMonitor => {
                write!(f, "No Battery Monitor")
            }
        }
    }
}

#[macro_export]
macro_rules! bail {
    ($msg:literal $(,)?) => {
        return $crate::FatError::fat_bail($msg)
    };
    ($fmt:literal, $($arg:tt)*) => {
        return $crate::FatError::fat_bail(&alloc::format!($fmt, $($arg)*))
    };
}

pub fn fat_bail<X>(message: &str) -> Result<X, FatError> {
    Err(FatError::String {
        error: message.to_string(),
    })
}

pub trait ContextExt<T> {
    fn context<C>(self, context: C) -> Result<T, FatError>
    where
        C: AsRef<str>;
}
impl<T> ContextExt<T> for Option<T> {
    fn context<C>(self, context: C) -> Result<T, FatError>
    where
        C: AsRef<str>,
    {
        match self {
            Some(value) => Ok(value),
            None => Err(FatError::PreconditionFailed {
                error: context.as_ref().to_string(),
            }),
        }
    }
}

impl From<Error<Infallible>> for FatError {
    fn from(error: Error<Infallible>) -> Self {
        FatError::OneWireError { error }
    }
}
impl From<littlefs2_core::Error> for FatError {
    fn from(value: littlefs2_core::Error) -> Self {
        FatError::LittleFSError { error: value }
    }
}

impl From<PathError> for FatError {
    fn from(value: PathError) -> Self {
        FatError::PathError { error: value }
    }
}

impl From<TryLockError> for FatError {
    fn from(value: TryLockError) -> Self {
        FatError::TryLockError { error: value }
    }
}

impl From<WifiError> for FatError {
    fn from(value: WifiError) -> Self {
        FatError::WifiError { error: value }
    }
}

impl From<serde_json::error::Error> for FatError {
    fn from(value: serde_json::Error) -> Self {
        FatError::SerdeError { error: value }
    }
}

impl From<SpawnError> for FatError {
    fn from(value: SpawnError) -> Self {
        FatError::SpawnError { error: value }
    }
}

impl From<esp_bootloader_esp_idf::partitions::Error> for FatError {
    fn from(value: esp_bootloader_esp_idf::partitions::Error) -> Self {
        FatError::PartitionError { error: value }
    }
}
