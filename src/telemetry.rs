//! Application-owned metrics for rollout and ownership transfer.
//!
//! Register once per runtime, then clone the handle for more controllers.
//! The application chooses when to export. Plain constructors remain silent.
//! Each successor needs its own runtime and handle.
//!
//! Enable `logging` to attach a bounded queue with `Telemetry::with_logging`.
//! The host forwards records to its Eden Logger with `LogDrain::flush`.
//! Request and control paths never invoke the host writer.
//!
//! ```
//! use live_handoff::{Connections, telemetry::{Telemetry, fast_telemetry::Runtime}};
//!
//! let runtime = Runtime::new(Default::default());
//! let metrics = Telemetry::register(&runtime);
//! let upgrade = metrics.upgrade(Connections::handoff());
//! assert_eq!(upgrade.status().active, 0);
//! let mut output = String::new();
//! metrics.export_prometheus(&mut output);
//! assert!(output.contains("live_handoff_requests_total"));
//! ```

#[cfg(feature = "logging")]
mod logging;
#[cfg(feature = "logging")]
use logging::{Event, Rejection};
#[cfg(feature = "logging")]
pub use logging::{LogDrain, LogFields, eden_logger};

use crate::observe::{Observer, Step};
use crate::rollout::{Handler, Health, Limits, Outcome, Phase, Refusal, Rollout, Wave};
use crate::{Activation, Connections, Endpoint, Halves, Operation, Progress, Shape, Upgrade};
use fast_telemetry::{
    Counter, DeriveLabel, ExportMetrics, LabeledCounter, LabeledHistogram, Runtime,
};
use std::fmt;
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The exact runtime and visitor API used by this feature.
pub use fast_telemetry;

/// Registry scope containing all controllers attached to a handle.
pub const SCOPE: &str = "live_handoff";

/// Compare equal workloads with and without a live change.
#[derive(Clone, Copy, Debug, DeriveLabel)]
#[label_name = "window"]
pub enum CpuWindow {
    /// The workload without a deployment.
    Baseline,
    /// The same workload with a deployment, including preparation.
    Rollout,
}

/// Shared counters and histograms for one application process.
///
/// Only fixed labels are recorded. No socket, operation, client, group, error
/// text or application data is passed to the exporter. Measurements are
/// cumulative and concurrent reads can observe a partially completed update.
#[derive(Clone)]
pub struct Telemetry(
    Arc<Metrics>,
    #[cfg(feature = "logging")] Option<logging::Producer>,
);

impl fmt::Debug for Telemetry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Telemetry").finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, DeriveLabel)]
#[label_name = "selection"]
enum Selection {
    BlueGreen,
    Canary,
    Connections,
    Group,
}

#[derive(Clone, Copy, Debug, DeriveLabel)]
#[label_name = "transition"]
enum Transition {
    ManualPause,
    ErrorPause,
    LatencyPause,
    SamplePause,
    Rollback,
    Expired,
    SealedExpired,
    Sealed,
    Promoting,
    Unconfirmed,
    Promoted,
    Fenced,
}

#[derive(Clone, Copy, Debug, DeriveLabel)]
#[label_name = "reason"]
enum Reason {
    Configuration,
    Selection,
    Phase,
    Health,
    PartialWave,
    InFlight,
    Operation,
    Disconnected,
    Exhausted,
}

#[derive(Clone, Copy, Debug, DeriveLabel)]
#[label_name = "policy"]
enum Policy {
    Handoff,
    Drain,
    Recycle,
}

#[derive(Clone, Copy, Debug, DeriveLabel)]
#[label_name = "outcome"]
pub(crate) enum Disposition {
    Drained,
    LostWorker,
    Recycled,
    HandedOff,
}

#[derive(Clone, Copy, Debug, DeriveLabel)]
#[label_name = "reason"]
pub(crate) enum Removal {
    Left,
    Cancelled,
    Forgotten,
}

#[derive(Clone, Copy, Debug, DeriveLabel)]
#[label_name = "event"]
pub(crate) enum Worker {
    Parked,
    ParkRefused,
    Resumed,
    Finished,
    Dropped,
}

#[derive(Clone, Copy, Debug, DeriveLabel)]
#[label_name = "event"]
pub(crate) enum GateEvent {
    Draining,
    DrainTimeout,
    Parking,
    Reopened,
    Unconfirmed,
    Confirmed,
}

#[derive(ExportMetrics)]
#[metric_prefix = "live_handoff"]
struct Metrics {
    #[help = "CPU time consumed by the measured service over matched windows"]
    cpu_nanoseconds_total: LabeledCounter<CpuWindow>,
    #[help = "Elapsed time for the service CPU measurements"]
    cpu_window_nanoseconds_total: LabeledCounter<CpuWindow>,
    #[help = "Rollout requests pinned to a handler before dispatch"]
    requests_started_total: LabeledCounter<Handler>,
    #[help = "Members removed from the rollout roster"]
    members_removed_total: LabeledCounter<Removal>,
    #[help = "Observed changes in candidate eligibility"]
    health_changes_total: LabeledCounter<Health>,
    #[help = "Worker actions including closes outside a gate attempt"]
    workers_total: LabeledCounter<Worker>,
    #[help = "TCP admission and ownership changes"]
    gate_events_total: LabeledCounter<GateEvent>,
    #[cfg(feature = "shardmap")]
    #[help = "Committed cache participants dropped without attempting activation"]
    cache_abandoned_total: LabeledCounter<Shape>,
    #[cfg(feature = "logging")]
    #[help = "Log events rejected before output by the bounded host queue"]
    log_rejections_total: LabeledCounter<Rejection>,
    #[help = "Completed rollout requests including failures and cancellations"]
    requests_total: LabeledCounter<Handler>,
    #[help = "Failed rollout requests including cancellations"]
    failures_total: LabeledCounter<Handler>,
    #[help = "Unfinished request guards dropped by the application"]
    cancellations_total: LabeledCounter<Handler>,
    #[help = "Time from request admission to completion or cancellation"]
    request_duration_nanoseconds: LabeledHistogram<Handler>,
    #[help = "Accepted rollout waves"]
    waves_total: LabeledCounter<Selection>,
    #[help = "Changes in rollout state excluding wave advances"]
    transitions_total: LabeledCounter<Transition>,
    #[help = "Refused rollout operations including request admission"]
    refusals_total: LabeledCounter<Reason>,
    #[help = "Elapsed time for each attempted control step including errors"]
    control_duration_nanoseconds: LabeledHistogram<Step>,
    #[help = "Control steps returning an error"]
    control_errors_total: LabeledCounter<Step>,
    #[help = "Elapsed source gate attempt through commit or reopening"]
    gate_duration_nanoseconds: LabeledHistogram<Policy>,
    #[help = "Prepared transfers abandoned before a commit attempt"]
    aborts_total: Counter,
    #[help = "New flows accepted for staging or tracking"]
    admissions_total: LabeledCounter<Shape>,
    #[help = "New flows refused while source admission is closed"]
    admission_errors_total: LabeledCounter<Shape>,
    #[help = "Source connections by final disposition within a gate attempt"]
    connections_total: LabeledCounter<Disposition>,
    #[help = "Successor activations including those with a lost reply"]
    activations_total: LabeledCounter<Shape>,
    #[help = "Successor activations unable to send the acknowledgement"]
    reply_errors_total: LabeledCounter<Shape>,
}

// Match the monotonic durations in Stats and Report, including sub-microsecond
// control calls. The histogram uses signed, machine-word sums internally.
const BOUNDS: &[u64] = &[
    100,
    500,
    1_000,
    5_000,
    10_000,
    50_000,
    100_000,
    500_000,
    1_000_000,
    5_000_000,
    10_000_000,
    50_000_000,
    100_000_000,
    500_000_000,
    1_000_000_000,
    10_000_000_000,
];

fn nanos(elapsed: Duration) -> u64 {
    elapsed.as_nanos().min(isize::MAX as u128) as u64
}

impl Telemetry {
    /// Register one metric group under [`SCOPE`]. Use clones of the returned
    /// handle to avoid duplicate series in the same runtime.
    pub fn register(runtime: &Runtime) -> Self {
        let shards = std::thread::available_parallelism().map_or(1, |n| n.get().min(64));
        let metrics = Metrics {
            cpu_nanoseconds_total: LabeledCounter::new(1),
            cpu_window_nanoseconds_total: LabeledCounter::new(1),
            requests_started_total: LabeledCounter::new(shards),
            members_removed_total: LabeledCounter::new(shards),
            health_changes_total: LabeledCounter::new(1),
            workers_total: LabeledCounter::new(shards),
            gate_events_total: LabeledCounter::new(1),
            #[cfg(feature = "shardmap")]
            cache_abandoned_total: LabeledCounter::new(1),
            #[cfg(feature = "logging")]
            log_rejections_total: LabeledCounter::new(shards),
            requests_total: LabeledCounter::new(shards),
            failures_total: LabeledCounter::new(shards),
            cancellations_total: LabeledCounter::new(shards),
            // fast-telemetry 0.11 sums shards as isize before exporting u64.
            // A single atomic sum avoids signed addition overflow on reads
            // when concurrent requests accumulate over 2^63 nanoseconds.
            request_duration_nanoseconds: LabeledHistogram::new(BOUNDS, 1),
            waves_total: LabeledCounter::new(1),
            transitions_total: LabeledCounter::new(1),
            refusals_total: LabeledCounter::new(shards),
            control_duration_nanoseconds: LabeledHistogram::new(BOUNDS, 1),
            control_errors_total: LabeledCounter::new(1),
            gate_duration_nanoseconds: LabeledHistogram::new(BOUNDS, 1),
            aborts_total: Counter::new(1),
            admissions_total: LabeledCounter::new(shards),
            admission_errors_total: LabeledCounter::new(shards),
            connections_total: LabeledCounter::new(shards),
            activations_total: LabeledCounter::new(1),
            reply_errors_total: LabeledCounter::new(1),
        };
        Self(
            runtime
                .register_metrics(SCOPE.into(), metrics)
                .into_metrics(),
            #[cfg(feature = "logging")]
            None,
        )
    }

    /// Append this group's Prometheus exposition to the application's buffer.
    /// The host can also use the runtime's scoped metric visitor.
    pub fn export_prometheus(&self, output: &mut String) {
        self.0.export_prometheus(output);
    }

    /// Record deltas over the same interval and return percent of one CPU.
    /// Supply process or cgroup CPU time, including retiring workers. Keep the
    /// same scope in both windows and subtract baseline from rollout for the
    /// change in percentage points. Concurrent threads can exceed 100 percent.
    pub fn record_cpu(&self, window: CpuWindow, cpu: Duration, wall: Duration) -> io::Result<f64> {
        if wall.is_zero() || cpu.as_nanos().max(wall.as_nanos()) > isize::MAX as u128 {
            return Err(crate::flow::invalid("invalid CPU measurement interval"));
        }
        self.0
            .cpu_nanoseconds_total
            .add(window, nanos(cpu) as isize);
        self.0
            .cpu_window_nanoseconds_total
            .add(window, nanos(wall) as isize);
        #[cfg(feature = "logging")]
        self.log(Event::Cpu(window, nanos(cpu), nanos(wall)));
        Ok(100.0 * cpu.as_secs_f64() / wall.as_secs_f64())
    }

    /// Observe rolling TCP worker operations without recording process or
    /// connection identifiers. Run the acceptor on a separate thread.
    #[cfg(feature = "supervisor")]
    pub fn supervisor(
        &self,
        listener: std::net::TcpListener,
        profile: u64,
    ) -> io::Result<(crate::supervisor::Supervisor, crate::supervisor::Acceptor)> {
        let (mut pool, acceptor) = crate::supervisor::Supervisor::new(listener, profile)?;
        pool.observer = Observer(Some(self.clone()));
        Ok((pool, acceptor))
    }

    /// Plan independent worker transfers with fixed control labels.
    ///
    /// The same [limits and operation rules](crate::groups::Schedule::new)
    /// apply as for a plain scheduler. No operation identifiers are exported.
    pub fn schedule(
        &self,
        operations: impl IntoIterator<Item = Operation>,
        limit: usize,
    ) -> Result<crate::groups::Schedule, crate::groups::Error> {
        self.measure(Step::GroupPlan, || {
            let mut plan = crate::groups::Schedule::new(operations, limit)?;
            plan.observer = Observer(Some(self.clone()));
            Ok(plan)
        })
    }

    /// Create an instrumented [`Rollout`] with the usual validity checks.
    pub fn rollout(
        &self,
        operation: Operation,
        expires: Instant,
        limits: Limits,
    ) -> Result<Rollout, Refusal> {
        self.measure(Step::StartRollout, || {
            Rollout::observed(operation, expires, limits, Observer(Some(self.clone())))
        })
        .inspect_err(|reason| self.refused(*reason))
    }

    /// Capture application progress with the same checks as [`Progress::record`].
    /// Only the result and elapsed time are recorded.
    pub fn checkpoint(
        &self,
        unread: &[u8],
        outbound: &[u8],
        sent: Option<usize>,
        halves: Halves,
    ) -> io::Result<Progress> {
        self.measure(Step::Checkpoint, || {
            Progress::record(unread, outbound, sent, halves)
        })
    }

    /// Restore saved bytes to the parser. See [`Progress::take_unread`].
    pub fn take_unread(&self, progress: &mut Progress) -> Vec<u8> {
        let Ok(bytes) = self.measure(Step::TakeUnread, || {
            Ok::<_, std::convert::Infallible>(progress.take_unread())
        });
        bytes
    }

    /// Write the saved tail, preserving partial progress on error.
    /// See [`Endpoint::flush_pending`].
    pub fn flush_pending(&self, endpoint: &mut Endpoint) -> io::Result<()> {
        self.measure(Step::FlushPending, || endpoint.flush_pending())
    }

    /// Create a source controller. Its workers and confirmations share this handle.
    pub fn upgrade(&self, policy: impl Into<Connections>) -> Upgrade {
        Upgrade::observed(policy.into(), Observer(Some(self.clone())))
    }

    /// Receive a TCP transfer in the successor. See [`Activation::receive`].
    pub fn receive(&self, profile: u64, shape: Shape, budget: Duration) -> io::Result<Activation> {
        let active = self.measure(Step::Receive, || {
            Activation::receive(profile, shape, budget)
        })?;
        self.activated(shape, active.reply_sent);
        Ok(active)
    }

    /// Receive a cached transfer in the successor. Activation is counted only
    /// when the returned participant successfully activates both resources.
    #[cfg(feature = "shardmap")]
    pub fn receive_cached(
        &self,
        profile: u64,
        shape: Shape,
        budget: Duration,
        dir: &std::path::Path,
        expected: crate::cache::Profile,
        import: impl FnOnce(
            &mut std::os::unix::net::UnixStream,
            crate::cache::Peer,
        ) -> Result<crate::cache::Staged, crate::cache::Error>,
    ) -> io::Result<crate::cache::Pending> {
        let mut pending = self.measure(Step::ReceiveCache, || {
            crate::cache::Pending::receive(profile, shape, budget, dir, expected, |stream, peer| {
                self.measure(Step::ImportCache, || import(stream, peer))
            })
        })?;
        pending.observe(self.clone(), shape);
        Ok(pending)
    }

    pub(crate) fn measure<T, E>(
        &self,
        step: Step,
        operation: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        let start = Instant::now();
        let result = operation();
        self.control(step, result.is_ok(), start.elapsed());
        result
    }

    fn control(&self, step: Step, success: bool, elapsed: Duration) {
        let ns = nanos(elapsed);
        self.0.control_duration_nanoseconds.record(step, ns);
        if !success {
            self.0.control_errors_total.inc(step);
        }
        #[cfg(feature = "logging")]
        self.log(Event::Control(step, success, ns));
    }

    pub(crate) fn started(&self, handler: Handler) {
        self.0.requests_started_total.inc(handler);
        #[cfg(feature = "logging")]
        self.log(Event::Started(handler));
    }

    pub(crate) fn removed(&self, reason: Removal) {
        self.0.members_removed_total.inc(reason);
        #[cfg(feature = "logging")]
        self.log(Event::Removed(reason));
    }

    pub(crate) fn health(&self, health: Health) {
        self.0.health_changes_total.inc(health);
        #[cfg(feature = "logging")]
        self.log(Event::Health(health));
    }

    pub(crate) fn request(
        &self,
        handler: Handler,
        outcome: Outcome,
        finished: bool,
        elapsed: Duration,
    ) {
        self.0.requests_total.inc(handler);
        let ns = nanos(elapsed);
        self.0.request_duration_nanoseconds.record(handler, ns);
        if outcome == Outcome::Failed {
            self.0.failures_total.inc(handler);
        }
        if !finished {
            self.0.cancellations_total.inc(handler);
            self.removed(Removal::Cancelled);
        }
        #[cfg(feature = "logging")]
        self.log(Event::Completed(handler, outcome, finished, ns));
    }

    pub(crate) fn wave(&self, wave: &Wave) {
        let selection = match wave {
            Wave::BlueGreen => Selection::BlueGreen,
            Wave::Canary(_) => Selection::Canary,
            Wave::Connections(_) => Selection::Connections,
            Wave::Group(_) => Selection::Group,
        };
        self.0.waves_total.inc(selection);
        #[cfg(feature = "logging")]
        self.log(Event::Wave(selection));
    }

    pub(crate) fn transition(&self, phase: Phase, health: Health) {
        let transition = match phase {
            Phase::Ready | Phase::Rolling => return,
            Phase::Paused => match health {
                Health::ErrorLimit => Transition::ErrorPause,
                Health::LatencyLimit => Transition::LatencyPause,
                Health::InsufficientSamples => Transition::SamplePause,
                Health::Healthy | Health::WarmingUp => Transition::ManualPause,
            },
            Phase::RolledBack => Transition::Rollback,
            Phase::Expired => Transition::Expired,
            Phase::SealedExpired => Transition::SealedExpired,
            Phase::Sealed => Transition::Sealed,
            Phase::Promoting(_) => Transition::Promoting,
            Phase::Unconfirmed(_) => Transition::Unconfirmed,
            Phase::Promoted(_) => Transition::Promoted,
            Phase::Fenced => Transition::Fenced,
        };
        self.0.transitions_total.inc(transition);
        #[cfg(feature = "logging")]
        self.log(Event::Transition(transition));
    }

    pub(crate) fn refused(&self, reason: Refusal) {
        let reason = match reason {
            Refusal::Configuration => Reason::Configuration,
            Refusal::Selection => Reason::Selection,
            Refusal::Phase(_) => Reason::Phase,
            Refusal::Health(_) => Reason::Health,
            Refusal::PartialWave => Reason::PartialWave,
            Refusal::InFlight => Reason::InFlight,
            Refusal::Operation => Reason::Operation,
            Refusal::Disconnected => Reason::Disconnected,
            Refusal::Exhausted => Reason::Exhausted,
        };
        self.0.refusals_total.inc(reason);
        #[cfg(feature = "logging")]
        self.log(Event::Refused(reason));
    }

    pub(crate) fn gate(&self, policy: Connections, elapsed: Duration) {
        let policy = match policy {
            Connections::Handoff => Policy::Handoff,
            Connections::Drain(_) => Policy::Drain,
            Connections::RecycleAll => Policy::Recycle,
        };
        let ns = nanos(elapsed);
        self.0.gate_duration_nanoseconds.record(policy, ns);
        #[cfg(feature = "logging")]
        self.log(Event::Gate(policy, ns));
    }

    pub(crate) fn gate_event(&self, event: GateEvent) {
        self.0.gate_events_total.inc(event);
        #[cfg(feature = "logging")]
        self.log(Event::GateChange(event));
    }

    pub(crate) fn workers(&self, event: Worker, count: usize) {
        if count > 0 {
            self.0.workers_total.add(event, count as isize);
            #[cfg(feature = "logging")]
            self.log(Event::Workers(event, count));
        }
    }

    pub(crate) fn admission(&self, flow: &crate::Flow, accepted: bool) {
        let shape = match flow {
            crate::Flow::Server(_) => Shape::Server,
            crate::Flow::Proxy { .. } => Shape::Proxy,
        };
        if accepted {
            self.0.admissions_total.inc(shape);
        } else {
            self.0.admission_errors_total.inc(shape);
        }
        #[cfg(feature = "logging")]
        self.log(Event::Admission(shape, accepted));
    }

    pub(crate) fn connections(&self, outcome: Disposition, count: usize) {
        if count > 0 {
            self.0.connections_total.add(outcome, count as isize);
            #[cfg(feature = "logging")]
            self.log(Event::Connections(outcome, count));
        }
    }

    pub(crate) fn aborted(&self) {
        self.0.aborts_total.inc();
        #[cfg(feature = "logging")]
        self.log(Event::Aborted);
    }

    #[cfg(feature = "shardmap")]
    pub(crate) fn cache_abandoned(&self, shape: Shape) {
        self.0.cache_abandoned_total.inc(shape);
        #[cfg(feature = "logging")]
        self.log(Event::CacheAbandoned(shape));
    }

    pub(crate) fn activated(&self, shape: Shape, reply_sent: bool) {
        self.0.activations_total.inc(shape);
        if !reply_sent {
            self.0.reply_errors_total.inc(shape);
        }
        #[cfg(feature = "logging")]
        self.log(Event::Activated(shape, reply_sent));
    }
}

/// Final observation by the host of a single parked TLS endpoint.
///
/// An error during live setup has no pause. The profile reports that error
/// directly. Use `Failed` only when a parked connection has no usable owner.
#[cfg(feature = "tls")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TlsOutcome {
    /// B has activated and is ready for dispatch.
    Promoted,
    /// A is serving again after an explicit rollback.
    RolledBack,
    /// A is serving again after a pre-commit refusal.
    Refused,
    /// Time to terminal failure or uncertainty, with no confirmed recovery.
    Failed,
}

#[cfg(feature = "tls")]
impl Telemetry {
    /// Record one observation from the supervisor, once per parked endpoint.
    ///
    /// Start when A stops serving this socket. Stop when the selected owner
    /// can serve, including any required exit, checks, flush and registration.
    /// For a failure stop when the failure is known. Its duration goes into
    /// a separate error series. Measure both ends on one monotonic clock.
    /// Do not sum worker phases or subtract setup from a request duration.
    pub fn record_tls_outcome(
        &self,
        endpoint: crate::tls::Endpoint,
        outcome: TlsOutcome,
        elapsed: Duration,
    ) {
        use crate::tls::Endpoint;
        let step = match (endpoint, outcome) {
            (Endpoint::Server, TlsOutcome::Promoted) => Step::TlsServerPromotePause,
            (Endpoint::Server, TlsOutcome::RolledBack) => Step::TlsServerRollbackPause,
            (Endpoint::Server, TlsOutcome::Refused) => Step::TlsServerRefusedPause,
            (Endpoint::Server, TlsOutcome::Failed) => Step::TlsServerFailedAttempt,
            (Endpoint::Client, TlsOutcome::Promoted) => Step::TlsClientPromotePause,
            (Endpoint::Client, TlsOutcome::RolledBack) => Step::TlsClientRollbackPause,
            (Endpoint::Client, TlsOutcome::Refused) => Step::TlsClientRefusedPause,
            (Endpoint::Client, TlsOutcome::Failed) => Step::TlsClientFailedAttempt,
        };
        self.control(step, outcome != TlsOutcome::Failed, elapsed);
    }

    /// Record deferred host cleanup, once per actual cleanup operation.
    /// Any work required to resume service belongs inside the pause.
    pub fn record_tls_cleanup(
        &self,
        endpoint: crate::tls::Endpoint,
        success: bool,
        elapsed: Duration,
    ) {
        use crate::tls::Endpoint;
        let step = match endpoint {
            Endpoint::Server => Step::TlsServerCleanup,
            Endpoint::Client => Step::TlsClientCleanup,
        };
        self.control(step, success, elapsed);
    }
}

/// Attach this handle to either TLS profile with `with_observer`.
/// The role and phase map to a fixed control step. No callback receives
/// the grant, endpoint state, peer address or an error string.
#[cfg(feature = "tls")]
impl crate::tls::Observer for Telemetry {
    fn observe(
        &self,
        endpoint: crate::tls::Endpoint,
        phase: crate::tls::Phase,
        success: bool,
        elapsed: Duration,
    ) {
        use crate::tls::{Endpoint, Phase};
        let step = match (endpoint, phase) {
            (Endpoint::Server, Phase::Prepare) => Step::TlsServerPrepare,
            (Endpoint::Server, Phase::Rollback) => Step::TlsServerRollback,
            (Endpoint::Server, Phase::Commit) => Step::TlsServerCommit,
            (Endpoint::Server, Phase::Stage) => Step::TlsServerStage,
            (Endpoint::Server, Phase::AwaitCommit) => Step::TlsServerAwaitCommit,
            (Endpoint::Server, Phase::WaitForExit) => Step::TlsServerWaitForExit,
            (Endpoint::Server, Phase::Reauthorize) => Step::TlsServerReauthorize,
            (Endpoint::Server, Phase::Activate) => Step::TlsServerActivate,
            (Endpoint::Client, Phase::Prepare) => Step::TlsClientPrepare,
            (Endpoint::Client, Phase::Rollback) => Step::TlsClientRollback,
            (Endpoint::Client, Phase::Commit) => Step::TlsClientCommit,
            (Endpoint::Client, Phase::Stage) => Step::TlsClientStage,
            (Endpoint::Client, Phase::AwaitCommit) => Step::TlsClientAwaitCommit,
            (Endpoint::Client, Phase::WaitForExit) => Step::TlsClientWaitForExit,
            (Endpoint::Client, Phase::Reauthorize) => Step::TlsClientReauthorize,
            (Endpoint::Client, Phase::Activate) => Step::TlsClientActivate,
        };
        self.control(step, success, elapsed);
    }

    fn observe_setup(
        &self,
        endpoint: crate::tls::Endpoint,
        stage: crate::tls::Setup,
        success: bool,
        elapsed: Duration,
    ) {
        use crate::tls::{Endpoint, Setup};
        let step = match (endpoint, stage) {
            (Endpoint::Server, Setup::Preflight) => Step::TlsServerPreflight,
            (Endpoint::Server, Setup::Accept) => Step::TlsServerAccept,
            (Endpoint::Client, Setup::Preflight) => Step::TlsClientPreflight,
            (Endpoint::Client, Setup::Accept) => Step::TlsClientAccept,
        };
        self.control(step, success, elapsed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_durations_export_across_the_signed_boundary() {
        let runtime = Runtime::new(Default::default());
        let metrics = Telemetry::register(&runtime);
        // Synthesize two long accumulations without waiting for wall time.
        let ns = (isize::MAX as u64 / 2) + 1;
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    metrics.request(
                        Handler::Source,
                        Outcome::Success,
                        true,
                        Duration::from_nanos(ns),
                    );
                });
            }
        });
        let mut text = String::new();
        metrics.export_prometheus(&mut text);
        assert!(text.contains(&format!(
            "live_handoff_request_duration_nanoseconds_sum{{handler=\"source\"}} {}\n",
            ns * 2
        )));
    }
}
