//! What went wrong inside a run, kept so that every slot asked afterwards says it again.

use alloc::string::String;

use cibucan::error;
use cibucan::guatiao::Status;
use cibucan::guatiao::library::ProviderError;

/// A failure, in words a person can read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fault {
    status: Status,
    message: String,
}

impl Fault {
    fn of(like: fn(&str) -> ProviderError, message: String) -> Fault {
        Fault {
            status: like("").status,
            message,
        }
    }

    pub(crate) fn unsupported(message: String) -> Fault {
        Fault::of(error::unsupported, message)
    }

    pub(crate) fn bad_value(message: String) -> Fault {
        Fault::of(error::bad_value, message)
    }

    pub(crate) fn gone(message: String) -> Fault {
        Fault::of(error::gone, message)
    }

    pub(crate) fn internal(message: String) -> Fault {
        Fault::of(error::internal, message)
    }

    pub(crate) fn message(&self) -> &str {
        &self.message
    }
}

impl From<Fault> for ProviderError {
    fn from(fault: Fault) -> ProviderError {
        ProviderError::new(fault.status, &fault.message)
    }
}
