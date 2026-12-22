//! What is written to a session, handed on by a thread of its own.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::io::Write;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};

/// How many written chunks may wait to be handed on. When this many are
/// waiting, a write takes nothing: that is the backpressure on whoever
/// feeds the session.
pub(crate) const QUEUED_WRITES: usize = 64;

/// What became of a write.
pub(crate) enum Taken {
    /// All of it was queued.
    All,
    /// None of it: the queue is full, or the input was closed.
    None,
    /// None of it, and none ever again: whatever read the input stopped.
    Gone,
}

/// The input of a session: a bounded queue, and a thread that writes
/// what is in it wherever it goes.
pub(crate) struct Fed {
    /// `None` once the input was closed.
    input: Option<SyncSender<Vec<u8>>>,
    queued: Arc<AtomicUsize>,
}

impl Fed {
    /// Starts a thread named `name` that writes to `sink`. Dropping
    /// `sink`, which the thread does when the input is closed, is what
    /// tells whatever reads it that its input is over.
    pub(crate) fn start<W>(name: &str, sink: W) -> std::io::Result<Fed>
    where
        W: Write + Send + 'static,
    {
        let (sender, chunks) = sync_channel(QUEUED_WRITES);
        let queued = Arc::new(AtomicUsize::new(0));
        let written = Arc::clone(&queued);
        std::thread::Builder::new()
            .name(name.to_string())
            .spawn(move || feed(sink, chunks, written))?;
        Ok(Fed {
            input: Some(sender),
            queued,
        })
    }

    /// Whether a write would be taken.
    pub(crate) fn writable(&self) -> bool {
        self.input.is_some() && self.queued.load(Ordering::SeqCst) < QUEUED_WRITES
    }

    /// Takes all of `src` or none of it.
    pub(crate) fn write(&mut self, src: &[u8]) -> Taken {
        let Some(input) = &self.input else {
            return Taken::None;
        };
        if src.is_empty() {
            return Taken::None;
        }
        // Counted first, so the feeding thread never decrements below zero.
        self.queued.fetch_add(1, Ordering::SeqCst);
        match input.try_send(src.to_vec()) {
            Ok(()) => Taken::All,
            Err(refused) => {
                self.queued.fetch_sub(1, Ordering::SeqCst);
                match refused {
                    TrySendError::Full(_) => Taken::None,
                    TrySendError::Disconnected(_) => Taken::Gone,
                }
            }
        }
    }

    /// Ends the input: what is queued is still written, and then the
    /// sink is dropped.
    pub(crate) fn close(&mut self) {
        self.input = None;
    }
}

/// Writes queued chunks until the queue is closed or the sink stops
/// taking them.
fn feed<W: Write>(mut sink: W, chunks: Receiver<Vec<u8>>, queued: Arc<AtomicUsize>) {
    for chunk in chunks {
        let written = sink.write_all(&chunk);
        queued.fetch_sub(1, Ordering::SeqCst);
        if written.is_err() {
            return;
        }
    }
}
