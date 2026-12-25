//! Opinionated [`tracing_subscriber`] initialization for `InOri` binaries.

use std::env;
use std::io;
use std::io::BufWriter;
use std::io::IsTerminal as _;
use std::io::Write;
use std::sync::Arc;
use std::sync::mpsc;
use std::sync::mpsc::SyncSender;
use std::thread;
use std::thread::JoinHandle;

use arc_swap::ArcSwapOption;
use tracing_core::Level;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::fmt;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::fmt::writer::MakeWriterExt as _;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::registry;
use tracing_subscriber::util::SubscriberInitExt as _;

// The global subscriber never drops; `WorkerGuard::drop` clears this slot to disconnect the worker.
// Invariant: never clone the inner `SyncSender`, or `WorkerGuard::drop` can deadlock in `join()`.
type SenderSlot = Arc<ArcSwapOption<SyncSender<Box<[u8]>>>>;

#[derive(Debug)]
struct BackgroundWriter(SenderSlot);

impl BackgroundWriter {
    fn spawn(sink: impl Write + Send + 'static) -> (Self, WorkerGuard) {
        const MAX_BUFFERED_EVENTS: usize = 1_024;

        let (sender, receiver) =
            mpsc::sync_channel::<Box<[u8]>>(MAX_BUFFERED_EVENTS);
        let (sender_slot, worker) = thread::Builder::new()
            .name(String::from("ino-tracing"))
            .spawn(move || {
                // Never hold a `StderrLock`: callers use `eprintln!` and `indicatif`.
                let mut buffered = BufWriter::new(sink);
                while let Ok(first_event) = receiver.recv() {
                    if buffered.write_all(&first_event).is_err() {
                        break;
                    }
                    while let Ok(next_event) = receiver.try_recv() {
                        if buffered.write_all(&next_event).is_err() {
                            return;
                        }
                    }
                    if buffered.flush().is_err() {
                        break;
                    }
                }
            })
            .map_or_else(
                |_| (ArcSwapOption::empty(), None),
                |worker| (ArcSwapOption::from_pointee(sender), Some(worker)),
            );
        let sender_slot = Arc::new(sender_slot);
        (
            Self(Arc::clone(&sender_slot)),
            WorkerGuard {
                sender: sender_slot,
                worker,
            },
        )
    }
}

impl Write for &BackgroundWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !buf.is_empty()
            && let Some(sender) = self.0.load().as_deref()
        {
            // Intentionally lossy.
            drop(sender.try_send(Box::from(buf)));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'writer> MakeWriter<'writer> for BackgroundWriter {
    type Writer = &'writer Self;

    fn make_writer(&'writer self) -> Self::Writer {
        self
    }
}

/// Flushes queued events and stops the background worker on drop.
///
/// Keep bound for the lifetime of `main`; dropping early ignores later
/// `INFO`/`DEBUG`/`TRACE` events, and `std::process::exit` may lose buffered events.
#[must_use = "Must keep the log guard alive (Don't use `let _` !)"]
#[derive(Debug)]
pub struct WorkerGuard {
    sender: SenderSlot,
    worker: Option<JoinHandle<()>>,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        self.sender.store(None);
        if let Some(worker) = self.worker.take() {
            drop(worker.join());
        }
    }
}

/// Install the workspace [`tracing_subscriber`] configuration on `stderr`.
///
/// Parses `RUST_LOG` as [`Targets`], falling back to `INFO` when unset or invalid.
/// `WARN`/`ERROR` write synchronously to `stderr`; `INFO`/`DEBUG`/`TRACE` go through
/// a lossy background worker flushed by the returned [`WorkerGuard`].
#[expect(clippy::inline_always, reason = "It eliminates crate boundary")]
#[inline(always)]
#[must_use = "Must keep the log guard alive (Don't use `let _` !)"]
pub fn init_tracing_subscriber() -> WorkerGuard {
    let (background_writer, guard) = BackgroundWriter::spawn(io::stderr());
    let writer = io::stderr
        .with_max_level(Level::WARN)
        .or_else(background_writer);

    let fmt_layer = fmt::layer()
        .with_writer(writer)
        .with_file(false)
        .with_line_number(false)
        .without_time()
        .with_ansi(io::stderr().is_terminal());

    let env_filter = env::var("RUST_LOG")
        .ok()
        .and_then(|value| value.parse::<Targets>().ok())
        .unwrap_or_else(|| Targets::new().with_default(LevelFilter::INFO));

    registry().with(fmt_layer).with(env_filter).init();

    guard
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::PoisonError;

    use super::*;

    #[derive(Clone, Default)]
    struct CapturedOutput(Arc<Mutex<Vec<u8>>>);

    impl Write for CapturedOutput {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn drains_on_drop_and_ignores_after_drop() {
        let output = CapturedOutput::default();
        let (background_writer, guard) =
            BackgroundWriter::spawn(output.clone());

        assert_eq!(
            background_writer.make_writer().write_all(b"one\n").ok(),
            Some(())
        );
        assert_eq!(
            background_writer.make_writer().write_all(b"two\n").ok(),
            Some(())
        );

        drop(guard);
        assert_eq!(
            background_writer.make_writer().write_all(b"after\n").ok(),
            Some(())
        );

        assert_eq!(
            output
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_slice(),
            b"one\ntwo\n".as_slice()
        );
    }
}
