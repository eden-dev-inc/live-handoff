//! Check the public export from the point of view of a host collector.
#![cfg(feature = "telemetry")]

use live_handoff::rollout::{Group, Handler, Limits, Outcome, Refusal, Rollout, Wave};
use live_handoff::telemetry::fast_telemetry::{
    HistogramSnapshot, MetricLabels, MetricMeta, MetricVisitor, Runtime,
};
use live_handoff::telemetry::{SCOPE, Telemetry};
use live_handoff::{Connections, Operation, Upgrade};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

const OP: Operation = Operation {
    id: 987654321,
    profile: 123456789,
};
const LIMITS: Limits = Limits {
    window: Duration::from_secs(30),
    min_samples: 1,
    max_error_bps: 0,
    max_latency: Duration::from_secs(10),
};

#[derive(Default)]
struct Capture(BTreeMap<String, u64>);

impl Capture {
    fn insert(&mut self, meta: MetricMeta<'_>, labels: MetricLabels<'_>, suffix: &str, value: u64) {
        let mut key = format!("{}{suffix}", meta.name);
        let mut labels = labels.iter();
        if let Some(label) = labels.next() {
            key.push_str(&format!("{{{}=\"{}\"}}", label.name, label.value));
        }
        assert!(labels.next().is_none());
        assert!(self.0.insert(key, value).is_none(), "duplicate series");
    }
}

impl MetricVisitor for Capture {
    fn counter(&mut self, meta: MetricMeta<'_>, labels: MetricLabels<'_>, value: i64) {
        self.insert(
            meta,
            labels,
            "",
            value.try_into().expect("nonnegative counter"),
        );
    }

    fn histogram(
        &mut self,
        meta: MetricMeta<'_>,
        labels: MetricLabels<'_>,
        h: &dyn HistogramSnapshot,
    ) {
        self.insert(meta, labels, "_count", h.count());
        self.insert(meta, labels, "_sum", h.sum());
    }

    fn gauge_i64(&mut self, _: MetricMeta<'_>, _: MetricLabels<'_>, _: i64) {
        panic!("unexpected gauge")
    }

    fn gauge_f64(&mut self, _: MetricMeta<'_>, _: MetricLabels<'_>, _: f64) {
        panic!("unexpected gauge")
    }
}

fn snapshot(runtime: &Runtime, handle: &Telemetry) -> BTreeMap<String, u64> {
    let mut capture = Capture::default();
    runtime.visit_metrics_for_scope(&SCOPE.into(), &mut capture);
    let mut text = String::new();
    handle.export_prometheus(&mut text);
    for line in text
        .lines()
        .filter(|s| s.starts_with("live_handoff_") && !s.contains("_bucket{"))
    {
        let (key, value) = line.split_once(' ').expect("Prometheus sample");
        assert_eq!(
            capture.0[key],
            value.parse::<u64>().expect("integer sample")
        );
    }
    capture.0
}

#[test]
fn matched_cpu_windows_measure_core_percentage_without_clamping() -> std::io::Result<()> {
    use live_handoff::telemetry::CpuWindow;
    let runtime = Runtime::new(Default::default());
    let metrics = Telemetry::register(&runtime);
    let wall = Duration::from_secs(2);
    let base = metrics.record_cpu(CpuWindow::Baseline, Duration::from_millis(500), wall)?;
    let roll = metrics.record_cpu(CpuWindow::Rollout, Duration::from_secs(3), wall)?;
    assert_eq!((base, roll, roll - base), (25.0, 150.0, 125.0));
    let values = snapshot(&runtime, &metrics);
    assert_eq!(
        values["live_handoff_cpu_nanoseconds_total{window=\"rollout\"}"],
        3_000_000_000
    );
    assert_eq!(
        values["live_handoff_cpu_window_nanoseconds_total{window=\"baseline\"}"],
        2_000_000_000
    );
    assert!(
        metrics
            .record_cpu(CpuWindow::Rollout, wall, Duration::ZERO)
            .is_err()
    );
    assert_eq!(snapshot(&runtime, &metrics), values);
    Ok(())
}

#[test]
fn scoped_export_preserves_original_handler_and_has_fixed_series() -> Result<(), Refusal> {
    let runtime = Runtime::new(Default::default());
    let metrics = Telemetry::register(&runtime);
    let empty = snapshot(&runtime, &metrics);
    let expires = Instant::now() + Duration::from_secs(300);
    let plain = Rollout::new(OP, expires, LIMITS)?;
    plain.register(None)?.begin()?.finish(Outcome::Success);
    let _ = Upgrade::new(Connections::handoff());
    assert_eq!(snapshot(&runtime, &metrics), empty);
    assert!(empty.values().all(|&v| v == 0));

    let r = metrics.clone().rollout(OP, expires, LIMITS)?;
    let mut client = r.register(Some(Group(u64::MAX)))?;
    let mut other = r.register(None)?;
    let source = other.begin()?;
    r.advance(&Wave::Connections([client.id()].into()))?;
    let candidate = client.begin()?;
    assert_eq!(candidate.handler(), Handler::Candidate);
    r.rollback()?;
    source.finish(Outcome::Failed);
    drop(candidate);
    assert!(matches!(client.begin(), Err(Refusal::Disconnected)));
    other.begin()?.finish(Outcome::Success);
    let status = r.status();
    let observed = snapshot(&runtime, &metrics);
    assert_eq!(runtime.registered_metrics_len(), 1);
    assert_eq!(runtime.scopes(), [SCOPE.into()]);
    assert!(observed.keys().eq(empty.keys()));
    for (name, stats, cancelled) in [
        ("source", status.source, 0),
        ("candidate", status.candidate, 1),
    ] {
        let read = |field: &str| observed[&format!("live_handoff_{field}{{handler=\"{name}\"}}")];
        assert_eq!(read("requests_total"), stats.completed);
        assert_eq!(read("failures_total"), 1);
        assert_eq!(read("cancellations_total"), cancelled);
        assert_eq!(read("request_duration_nanoseconds_count"), stats.completed);
        assert_eq!(
            u128::from(read("request_duration_nanoseconds_sum")),
            stats.total_latency.as_nanos()
        );
    }
    assert_eq!(
        observed["live_handoff_waves_total{selection=\"connections\"}"],
        1
    );
    assert_eq!(
        observed["live_handoff_refusals_total{reason=\"disconnected\"}"],
        1
    );

    let separate = Runtime::new(Default::default());
    assert_eq!(snapshot(&separate, &Telemetry::register(&separate)), empty);
    Ok(())
}

#[test]
fn concurrent_controllers_share_one_registration() {
    let runtime = Runtime::new(Default::default());
    let handle = Telemetry::register(&runtime);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            let handle = handle.clone();
            scope.spawn(move || {
                let r = handle
                    .rollout(OP, Instant::now() + Duration::from_secs(300), LIMITS)
                    .expect("controller");
                let mut peer = r.register(None).expect("client");
                for _ in 0..64 {
                    peer.begin()
                        .expect("source request")
                        .finish(Outcome::Success);
                }
            });
        }
    });
    let samples = snapshot(&runtime, &handle);
    assert_eq!(
        samples["live_handoff_requests_total{handler=\"source\"}"],
        256
    );
    assert_eq!(
        samples["live_handoff_request_duration_nanoseconds_count{handler=\"source\"}"],
        256
    );
    assert_eq!(runtime.registered_metrics_len(), 1);
}

#[cfg(feature = "tls")]
#[test]
fn tls_setup_and_terminal_failures_cannot_inflate_completed_pauses() {
    use live_handoff::telemetry::TlsOutcome;
    use live_handoff::tls::{Endpoint, Observer, Setup};

    let runtime = Runtime::new(Default::default());
    let metrics = Telemetry::register(&runtime);
    let server = Endpoint::Server;
    metrics.observe_setup(server, Setup::Preflight, false, Duration::from_secs(1));
    metrics.observe_setup(server, Setup::Preflight, true, Duration::from_secs(2));
    metrics.record_tls_outcome(server, TlsOutcome::Promoted, Duration::from_micros(61));
    metrics.record_tls_outcome(server, TlsOutcome::Failed, Duration::from_secs(3));
    metrics.record_tls_cleanup(server, false, Duration::from_millis(4));

    let observed = snapshot(&runtime, &metrics);
    for (step, attempts, ns, failures) in [
        ("preflight", 2, 3_000_000_000, 1),
        ("promote_pause", 1, 61_000, 0),
        ("rollback_pause", 0, 0, 0),
        ("refused_pause", 0, 0, 0),
        ("failed_attempt", 1, 3_000_000_000, 1),
        ("cleanup", 1, 4_000_000, 1),
    ] {
        let read = |field: &str| {
            observed[&format!("live_handoff_control_{field}{{step=\"tls_server_{step}\"}}")]
        };
        assert_eq!(read("duration_nanoseconds_count"), attempts);
        assert_eq!(read("duration_nanoseconds_sum"), ns);
        assert_eq!(read("errors_total"), failures);
    }
}

#[test]
fn worker_groups_record_only_fixed_step_labels() -> Result<(), live_handoff::groups::Error> {
    use live_handoff::groups::Event;

    let runtime = Runtime::new(Default::default());
    let metrics = Telemetry::register(&runtime);
    let mut plan = metrics.schedule(
        (0..3).map(|n| Operation {
            id: OP.id + n,
            ..OP
        }),
        2,
    )?;
    let slow = plan.start().expect("slow");
    let ready = plan.start().expect("fast");
    assert!(plan.start().is_none());
    plan.record(ready, Event::BeginCommit)?;
    plan.record(ready, Event::Unconfirmed)?;
    assert!(plan.record(ready, Event::Restored).is_err());
    plan.record(ready, Event::Activated)?;
    let last = plan.start().expect("replacement");
    plan.record(last, Event::Stopped)?;
    plan.record(slow, Event::Restored)?;
    assert!(plan.is_finished());
    let observed = snapshot(&runtime, &metrics);
    for (step, count, errors) in [
        ("plan", 1, 0),
        ("start", 3, 0),
        ("commit", 1, 0),
        ("unconfirmed", 1, 0),
        ("activated", 1, 0),
        ("restored", 2, 1),
        ("stopped", 1, 0),
    ] {
        let label = format!("{{step=\"group_{step}\"}}");
        assert_eq!(
            observed[&format!("live_handoff_control_duration_nanoseconds_count{label}")],
            count
        );
        assert_eq!(
            observed[&format!("live_handoff_control_errors_total{label}")],
            errors
        );
    }
    Ok(())
}
