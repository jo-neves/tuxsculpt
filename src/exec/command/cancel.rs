//! Stopping an install safely with Ctrl+C or a termination signal.

use std::{
    io::{self, Write as _},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
};

use signal_hook::{
    consts::{SIGHUP, SIGINT, SIGTERM},
    iterator::Signals,
};

use crate::exec::Failure;

/// Counts how often the user asked to stop. The first request lets the current step finish. The
/// second one stops it.
#[derive(Debug, Clone, Default)]
pub(in crate::exec) struct Cancel {
    requests: Arc<AtomicUsize>,
    explained: Arc<AtomicBool>,
}

impl Cancel {
    /// Returns one that already listens for signals.
    pub(in crate::exec) fn on_signals() -> io::Result<Self> {
        let cancel = Self::default();
        cancel.listen()?;
        Ok(cancel)
    }

    /// Starts listening for signals.
    pub(in crate::exec) fn listen(&self) -> io::Result<()> {
        let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP])?;
        let listener = self.clone();
        thread::spawn(move || {
            for _ in signals.forever() {
                listener.request();
                if listener.requests() == 1 {
                    say("Stopping after this step. Press Ctrl+C again to stop it now.");
                }
            }
        });
        Ok(())
    }

    pub(in crate::exec) fn request(&self) {
        self.requests.fetch_add(1, Ordering::SeqCst);
    }

    /// Returns how often the user asked to stop.
    pub(in crate::exec) fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }

    /// Fails when the user asked to stop.
    pub(in crate::exec) fn check(&self) -> Result<(), Failure> {
        if self.requests() > 0 {
            return Err(Failure::Cancelled);
        }
        Ok(())
    }

    /// Returns whether the current step has to stop too.
    pub(in crate::exec) fn is_urgent(&self) -> bool {
        self.requests() > 1
    }

    /// Says once why the current step can't be stopped.
    pub(in crate::exec) fn explain_wait(&self) {
        if !self.explained.swap(true, Ordering::SeqCst) {
            say("Stopping now would leave this step half done, so it has to finish first.");
        }
    }
}

fn say(message: &str) {
    tracing::info!(message, "Told the user");
    // Nothing else can be done when standard error is closed.
    let _ = writeln!(io::stderr(), "{message}");
}
