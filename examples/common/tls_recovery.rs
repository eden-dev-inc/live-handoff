//! Test-only synchronization for the interruption scenarios.
//! Observe completed phases without doing I/O on a TLS callback.

use super::{TIMEOUT, tls};
use std::io::{self, Write};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

type Sink = Option<Arc<dyn tls::Observer>>;

struct Reports {
    forward: Sink,
    events: mpsc::SyncSender<u8>,
}

impl tls::Observer for Reports {
    fn observe(&self, endpoint: tls::Endpoint, phase: tls::Phase, ok: bool, elapsed: Duration) {
        if let Some(sink) = &self.forward {
            sink.observe(endpoint, phase, ok, elapsed);
        }
        let event = match (phase, ok) {
            (tls::Phase::AwaitCommit, true) => b'K',
            (tls::Phase::WaitForExit, true) => b'E',
            (tls::Phase::WaitForExit, false) => b'T',
            _ => return,
        };
        // One commit and one exit result. The supervisor checks both.
        let _ = self.events.try_send(event);
    }

    fn observe_setup(
        &self,
        endpoint: tls::Endpoint,
        step: tls::Setup,
        ok: bool,
        elapsed: Duration,
    ) {
        if let Some(sink) = &self.forward {
            sink.observe_setup(endpoint, step, ok, elapsed);
        }
    }
}

pub(super) struct Witness(Option<JoinHandle<io::Result<()>>>);

impl Witness {
    /// Only B publishes these markers. Its receive call remains synchronous.
    pub(super) fn start(
        host: &UnixStream,
        case: &str,
        source: bool,
        observer: &mut Sink,
    ) -> io::Result<Self> {
        if source
            || !matches!(
                case,
                "missing-report" | "exit-delay" | "exit-expiry" | "post-commit" | "post-activation"
            )
        {
            return Ok(Self(None));
        }
        let mut report = host.try_clone()?;
        let (events, rx) = mpsc::sync_channel(2);
        *observer = Some(Arc::new(Reports {
            forward: observer.take(),
            events,
        }));
        let task = thread::Builder::new().spawn(move || {
            for _ in 0..2 {
                let event = rx.recv_timeout(TIMEOUT).map_err(io::Error::other)?;
                report.write_all(&[event])?;
            }
            Ok(())
        })?;
        Ok(Self(Some(task)))
    }

    pub(super) fn finish(self) -> io::Result<()> {
        if let Some(task) = self.0 {
            task.join()
                .map_err(|_| io::Error::other("witness panicked"))??;
        }
        Ok(())
    }
}
