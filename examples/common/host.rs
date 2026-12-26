//! Process-local wiring shared by the demonstration applications.
//! The library never chooses an exporter or output stream for the service.

#[cfg(feature = "logging")]
use live_handoff::telemetry::{LogDrain, eden_logger};
#[cfg(feature = "telemetry")]
use live_handoff::telemetry::{Telemetry, fast_telemetry::Runtime};
use live_handoff::{Activation, Connections, Endpoint, Halves, Progress, Shape, Upgrade};
use std::io;
use std::time::Duration;

/// One registration for a source or successor process.
pub struct Host {
    #[cfg(feature = "telemetry")]
    role: &'static str,
    #[cfg(feature = "telemetry")]
    runtime: std::sync::Arc<Runtime>,
    /// The same handle observes rollout, TCP and optional cache operations.
    #[cfg(feature = "telemetry")]
    pub metrics: Telemetry,
    #[cfg(feature = "logging")]
    logs: LogDrain,
}

impl Host {
    /// Each application build independently opts into the telemetry feature.
    pub fn new(role: &'static str) -> Self {
        Self::with_capacity(role, 256)
    }

    /// Select a small queue to exercise logger pressure without changing ownership.
    pub fn with_capacity(_role: &'static str, _capacity: usize) -> Self {
        #[cfg(feature = "telemetry")]
        let runtime = Runtime::new(Default::default());
        #[cfg(feature = "telemetry")]
        let metrics = Telemetry::register(&runtime);
        #[cfg(feature = "logging")]
        let (metrics, logs) = {
            // The host alone selects output. Never mix logs with the protocol on stdout.
            eden_logger::init(eden_logger::WriterConfig {
                format: eden_logger::LogFormat::Json,
                ..Default::default()
            });
            metrics.with_logging(_capacity)
        };
        Self {
            #[cfg(feature = "telemetry")]
            role: _role,
            #[cfg(feature = "telemetry")]
            metrics,
            #[cfg(feature = "logging")]
            logs,
            #[cfg(feature = "telemetry")]
            runtime,
        }
    }

    /// Capture a checkpoint without recording any bytes in diagnostics.
    pub fn checkpoint(
        &self,
        unread: &[u8],
        outbound: &[u8],
        sent: Option<usize>,
        halves: Halves,
    ) -> io::Result<Progress> {
        #[cfg(feature = "telemetry")]
        return self.metrics.checkpoint(unread, outbound, sent, halves);
        #[cfg(not(feature = "telemetry"))]
        Progress::record(unread, outbound, sent, halves)
    }

    /// Return the unread prefix to the parser.
    pub fn take_unread(&self, progress: &mut Progress) -> Vec<u8> {
        #[cfg(feature = "telemetry")]
        return self.metrics.take_unread(progress);
        #[cfg(not(feature = "telemetry"))]
        progress.take_unread()
    }

    /// Send exactly the rest of a partial write.
    pub fn flush_pending(&self, endpoint: &mut Endpoint) -> io::Result<()> {
        #[cfg(feature = "telemetry")]
        return self.metrics.flush_pending(endpoint);
        #[cfg(not(feature = "telemetry"))]
        endpoint.flush_pending()
    }

    /// Start a source controller.
    pub fn upgrade(&self, policy: impl Into<Connections>) -> Upgrade {
        #[cfg(feature = "telemetry")]
        return self.metrics.upgrade(policy);
        #[cfg(not(feature = "telemetry"))]
        Upgrade::new(policy)
    }

    /// Compare the source's final report to its metrics after the decision.
    pub fn report(&self, _report: live_handoff::Report) {
        #[cfg(feature = "telemetry")]
        eprintln!(
            "gate_ns {} owner={:?} handed_off={} drained={} recycled={} unresolved={}",
            _report.elapsed.as_nanos(),
            _report.owner,
            _report.handed_off,
            _report.drained,
            _report.recycled,
            _report.unresolved
        );
    }

    /// Activate a TCP successor.
    pub fn receive(&self, profile: u64, shape: Shape, budget: Duration) -> io::Result<Activation> {
        #[cfg(feature = "telemetry")]
        return self.metrics.receive(profile, shape, budget);
        #[cfg(not(feature = "telemetry"))]
        Activation::receive(profile, shape, budget)
    }
}

#[cfg(feature = "telemetry")]
impl Drop for Host {
    fn drop(&mut self) {
        // The examples use stdout for the application protocol. Export only
        // at shutdown, outside the timed intervals and ownership operations.
        use std::io::Write;
        debug_assert_eq!(self.runtime.registered_metrics_len(), 1);
        #[cfg(feature = "logging")]
        {
            eprintln!("# LOGS {}", self.role);
            self.logs.flush();
            eprintln!("# DONE {}", self.role);
        }
        let mut output = format!("# BEGIN {}\n", self.role);
        self.metrics.export_prometheus(&mut output);
        let _ = writeln!(std::io::stderr().lock(), "{output}# END {}", self.role);
    }
}
