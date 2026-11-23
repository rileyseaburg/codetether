//! Observe blocked termination signals through Linux procfs. The executable
//! must be launched with GNU env --default-signal=INT,TERM,CHLD
//! --block-signal=INT,TERM so handlers and unsafe signal FFI are unnecessary.
use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Interrupt,
    Terminate,
}
impl Signal {
    pub fn number(self) -> u8 {
        match self {
            Self::Interrupt => 2,
            Self::Terminate => 15,
        }
    }
    pub fn exit_code(self) -> u8 {
        128 + self.number()
    }
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Interrupt => "INT",
            Self::Terminate => "TERM",
        }
    }
}

const MASK: u64 = (1 << (2 - 1)) | (1 << (15 - 1));
const ERROR: &str = "job_signal_monitor_unavailable";

pub struct SignalMonitor {
    state: Arc<AtomicU8>,
    cancelled: Arc<AtomicBool>,
    stop: mpsc::SyncSender<()>,
}

impl SignalMonitor {
    pub fn start() -> Result<Self, &'static str> {
        if !cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
            return Err(ERROR);
        }
        let status = fs::read_to_string("/proc/self/status").map_err(|_| ERROR)?;
        if field(&status, "SigBlk:")? & MASK != MASK || field(&status, "SigIgn:")? & MASK != 0 {
            return Err("job_signal_mask_invalid");
        }
        let state = Arc::new(AtomicU8::new(0));
        let cancelled = Arc::new(AtomicBool::new(false));
        let thread_state = Arc::clone(&state);
        let thread_cancelled = Arc::clone(&cancelled);
        let (stop, stopped) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("job-signals".into())
            .spawn(move || {
                loop {
                    let next = match pending() {
                        Ok(None) => 0,
                        Ok(Some(signal)) => signal.number(),
                        Err(_) => 255,
                    };
                    if next != 0 {
                        let _ = thread_state.compare_exchange(
                            0,
                            next,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        );
                        thread_cancelled.store(true, Ordering::Release);
                        return;
                    }
                    match stopped.recv_timeout(Duration::from_millis(50)) {
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        _ => return,
                    }
                }
            })
            .map_err(|_| ERROR)?;
        Ok(Self {
            state,
            cancelled,
            stop,
        })
    }

    /// Shared cancellation flag for credential waiting and workspace audits.
    pub fn cancelled(&self) -> &AtomicBool {
        &self.cancelled
    }

    pub fn signal(&self) -> Result<Option<Signal>, &'static str> {
        // Finalization must not rely on the background poll interval: a signal
        // may have arrived immediately before the result is about to be saved.
        if self.state.load(Ordering::Acquire) == 0 {
            let next = match pending() {
                Ok(Some(signal)) => signal.number(),
                Ok(None) => 0,
                Err(_) => 255,
            };
            if next != 0 {
                let _ = self
                    .state
                    .compare_exchange(0, next, Ordering::AcqRel, Ordering::Acquire);
                self.cancelled.store(true, Ordering::Release);
            }
        }
        match self.state.load(Ordering::Acquire) {
            0 => Ok(None),
            2 => Ok(Some(Signal::Interrupt)),
            15 => Ok(Some(Signal::Terminate)),
            _ => Err(ERROR),
        }
    }
}
impl Drop for SignalMonitor {
    fn drop(&mut self) {
        let _ = self.stop.try_send(());
    }
}

fn field(status: &str, name: &str) -> Result<u64, &'static str> {
    status
        .lines()
        .find_map(|line| line.strip_prefix(name))
        .and_then(|value| u64::from_str_radix(value.trim(), 16).ok())
        .ok_or(ERROR)
}
fn pending() -> Result<Option<Signal>, &'static str> {
    // /proc/self/status addresses the leader, including thread-directed signals
    // for it; ShdPnd additionally covers process-directed signals.
    let status = fs::read_to_string("/proc/self/status").map_err(|_| ERROR)?;
    let bits = field(&status, "SigPnd:")? | field(&status, "ShdPnd:")?;
    // Standard pending signals have no arrival order. Prefer TERM if both are
    // already pending when observed, and retain that first observation.
    if bits & (1 << 14) != 0 {
        Ok(Some(Signal::Terminate))
    } else if bits & (1 << 1) != 0 {
        Ok(Some(Signal::Interrupt))
    } else {
        Ok(None)
    }
}
