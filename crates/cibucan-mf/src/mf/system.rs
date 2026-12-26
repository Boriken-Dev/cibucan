//! Media Foundation started and kept, and the events a thread waits on.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use core::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::MediaFoundation::{
    MF_VERSION, MFSTARTUP_NOSOCKET, MFShutdown, MFStartup,
};
use windows::Win32::System::Com::{CO_MTA_USAGE_COOKIE, CoDecrementMTAUsage, CoIncrementMTAUsage};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};

use crate::fault::Fault;

/// Media Foundation, started, and COM's multithreaded apartment, kept: both last until the last holder lets go.
///
/// Every picture handed on holds one, so the libraries its objects come from stay loaded after the run that made it
/// is gone, whatever apartment the thread that drops it is in.
#[derive(Debug)]
pub(crate) struct Platform {
    apartment: CO_MTA_USAGE_COOKIE,
}

// SAFETY: the cookie is a token, given back once from any thread; it is never followed as a pointer here.
unsafe impl Send for Platform {}
// SAFETY: as above; nothing is done through `&Platform`.
unsafe impl Sync for Platform {}

impl Platform {
    pub(crate) fn start() -> Result<Arc<Platform>, Fault> {
        // SAFETY: takes nothing; the cookie is given back in `drop`.
        let apartment =
            unsafe { CoIncrementMTAUsage() }.map_err(|error| said("COM did not start", &error))?;
        // SAFETY: matched by one `MFShutdown` in `drop`.
        if let Err(error) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) } {
            // SAFETY: the cookie just taken, given back once.
            let _ = unsafe { CoDecrementMTAUsage(apartment) };
            return Err(Fault::unsupported(format!(
                "Media Foundation did not start: {}",
                words(&error)
            )));
        }
        Ok(Arc::new(Platform { apartment }))
    }
}

impl Drop for Platform {
    fn drop(&mut self) {
        // SAFETY: the last holder: nothing of Media Foundation's made through this is left. Each is matched with
        // its start.
        unsafe {
            let _ = MFShutdown();
            let _ = CoDecrementMTAUsage(self.apartment);
        }
    }
}

/// An error of the system's, as it says it.
pub(crate) fn words(error: &windows::core::Error) -> String {
    let message = error.message();
    let message = message.trim().trim_end_matches('.');
    let code = error.code().0 as u32;
    if message.is_empty() {
        format!("{code:#010x}")
    } else {
        format!("{message} ({code:#010x})")
    }
}

/// `what` went wrong, and the system's words for why.
pub(crate) fn said(what: &str, error: &windows::core::Error) -> Fault {
    Fault::internal(format!("{what}: {}", words(error)))
}

/// An event of the system's that wakes one wait each time it is set.
#[derive(Debug)]
pub(crate) struct Event(HANDLE);

// SAFETY: an event's handle may be used from any thread, and is closed once, in `drop`.
unsafe impl Send for Event {}
// SAFETY: as above: setting and waiting are the system's own to serialize.
unsafe impl Sync for Event {}

impl Event {
    pub(crate) fn new() -> Result<Event, Fault> {
        // SAFETY: an unnamed event with no security attributes.
        unsafe { CreateEventW(None, false, false, None) }
            .map(Event)
            .map_err(|error| said("no event could be made", &error))
    }

    pub(crate) fn set(&self) {
        // SAFETY: the handle is open while `self` is.
        let _ = unsafe { SetEvent(self.0) };
    }

    pub(crate) fn handle(&self) -> HANDLE {
        self.0
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: opened by `new`, closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Sleeps until one of `events` is set and answers which; `None` when `most` passed first.
pub(crate) fn wait(events: &[&Event], most: Option<Duration>) -> Option<usize> {
    let mut handles = [HANDLE::default(); 4];
    let count = events.len().min(handles.len());
    for (handle, event) in handles.iter_mut().zip(events) {
        *handle = event.0;
    }
    let most = most.map_or(INFINITE, |most| {
        u32::try_from(most.as_millis()).unwrap_or(INFINITE - 1)
    });
    // SAFETY: each handle is an event borrowed across the call.
    let woke = unsafe { WaitForMultipleObjects(&handles[..count], false, most) };
    let at = woke.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
    (at < count).then_some(at)
}
