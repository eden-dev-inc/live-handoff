//! Consumer tests for the real Eden Logger sink. This binary owns its
//! process-wide logger. Each test restores the filter before releasing it.
#![cfg(feature = "logging")]

use live_handoff::rollout::{Group, Handler, Limits, Outcome, Phase, Wave};
use live_handoff::telemetry::{
    LogFields, Telemetry,
    eden_logger::{self, LogLevel, LogTarget, WriterConfig},
    fast_telemetry::Runtime,
};
use live_handoff::{Halves, Operation};
use std::sync::{Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

static LOGGER: Mutex<()> = Mutex::new(());
const OP: Operation = Operation {
    id: 990001,
    profile: 1729002,
};
const LIMITS: Limits = Limits {
    window: Duration::from_secs(30),
    min_samples: 1,
    max_error_bps: 0,
    max_latency: Duration::from_secs(10),
};

fn setup() -> MutexGuard<'static, ()> {
    let guard = LOGGER.lock().expect("serialize logger tests");
    eden_logger::init(WriterConfig {
        target: LogTarget::StructuredSink,
        ..Default::default()
    });
    eden_logger::clear_filter();
    guard
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(300)
}

fn read(handle: &Telemetry, name: &str) -> u64 {
    let mut output = String::new();
    handle.export_prometheus(&mut output);
    let prefix = format!("live_handoff_{name} ");
    output
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .expect("metric")
        .parse()
        .expect("integer")
}

#[test]
fn typed_records_distinguish_failures_cancellations_and_refusals() {
    let _guard = setup();
    let runtime = Runtime::new(Default::default());
    let plain = Telemetry::register(&runtime);
    let (handle, mut logs) = plain.with_logging(64);
    let (tx, rx) = mpsc::channel();
    let _sink = eden_logger::register_sink::<LogFields, _>(move |event| {
        assert!(!event.should_send_to_client());
        assert_eq!(event.feature.as_deref(), Some("live_handoff"));
        assert!(event.trace_id.is_none() && event.span_id.is_none());
        assert!(event.additional.is_empty() && event.error_code.is_none());
        for private in ["990001", "1729002", "12345678", "example body"] {
            assert!(!event.message.contains(private));
            assert!(!event.request.value.contains(private));
        }
        tx.send((event.level, event.request)).expect("collector");
    })
    .expect("host sink");

    // Neither a plain host nor an earlier clone is silently subscribed.
    let _ = plain.rollout(OP, deadline(), LIMITS).expect("metrics only");
    assert_eq!(logs.flush(), 0);
    handle
        .record_cpu(
            live_handoff::telemetry::CpuWindow::Rollout,
            Duration::from_millis(8),
            Duration::from_millis(40),
        )
        .expect("service CPU");
    let rollout = handle.rollout(OP, deadline(), LIMITS).expect("rollout");
    let mut a = rollout.register(Some(Group(12345678))).expect("A");
    let mut b = rollout.register(None).expect("B");
    let mut c = rollout.register(None).expect("C");
    a.begin().expect("first A").finish(Outcome::Failed);
    rollout.advance(&Wave::BlueGreen).expect("advance");
    let in_flight = b.begin().expect("candidate");
    assert_eq!(in_flight.handler(), Handler::Candidate);
    assert_eq!(
        read(&handle, "requests_started_total{handler=\"candidate\"}"),
        1
    );
    assert_eq!(read(&handle, "requests_total{handler=\"candidate\"}"), 0);
    rollout.rollback().expect("rollback");
    drop(in_flight);
    assert!(b.begin().is_err());
    drop(b);
    assert!(
        handle
            .checkpoint(&[], b"example body", None, Halves::default())
            .is_err()
    );
    std::mem::forget(c.begin().expect("forgotten"));
    drop(c);
    assert_eq!(rollout.status().phase, Phase::Fenced);
    rollout.fence();
    drop(a);

    assert!(rx.try_recv().is_err(), "no callback on the control path");
    let n = logs.flush();
    let events: Vec<_> = rx.try_iter().collect();
    assert_eq!(n, events.len());
    assert_eq!(logs.flush(), 0);
    let one = |code, value| {
        let mut matching = events
            .iter()
            .filter(|(_, f)| f.code == code && f.value == value);
        let event = matching.next().expect("missing event");
        assert!(matching.next().is_none(), "duplicate event");
        event
    };
    let (_, cpu) = one("LH160", "rollout");
    assert_eq!((cpu.count, cpu.elapsed_ns), (8_000_000, Some(40_000_000)));
    for (code, handler) in [("LH122", "source"), ("LH123", "candidate")] {
        let (level, fields) = one(code, handler);
        assert_eq!(*level, LogLevel::Warn);
        assert_eq!(fields.dimension, "handler");
        assert_eq!(
            fields.elapsed_ns,
            Some(read(
                &handle,
                &format!("request_duration_nanoseconds_sum{{handler=\"{handler}\"}}")
            ))
        );
    }
    // A host merging contexts must keep one coherent event, including the
    // absence of a duration when a refusal replaces a completed request.
    let failure = one("LH122", "source").1;
    let refusal = one("LH112", "disconnected").1;
    let context = eden_logger::LogContext::new().with_request(failure);
    let context = context.merge(eden_logger::LogContext::default());
    assert_eq!(context.request, failure);
    let merged = context.merge(eden_logger::LogContext::new().with_request(refusal));
    assert_eq!(merged.request, refusal);
    assert!(merged.request.elapsed_ns.is_none());
    assert_eq!(format!("{handle:?}"), "Telemetry { .. }");
    one("LH114", "cancelled");
    one("LH114", "left");
    assert_eq!(one("LH114", "forgotten").0, LogLevel::Error);
    one("LH111", "fenced");
    one("LH112", "disconnected");
    one("LH101", "checkpoint");
    one("LH100", "fence");
    assert_eq!(runtime.registered_metrics_len(), 1);
}

#[test]
fn a_stalled_writer_cannot_hold_routing_or_lose_metrics() {
    let _guard = setup();
    let runtime = Runtime::new(Default::default());
    let (handle, mut logs) = Telemetry::register(&runtime).with_logging(1);
    let (entered, ready) = mpsc::sync_channel(1);
    let (release, resume) = mpsc::sync_channel(1);
    let resume = Mutex::new(resume);
    let _sink = eden_logger::register_sink::<LogFields, _>(move |_| {
        entered.send(()).expect("entered");
        resume
            .lock()
            .expect("release lock")
            .recv_timeout(Duration::from_secs(10))
            .expect("release");
    })
    .expect("sink");
    let rollout = handle
        .rollout(OP, deadline(), LIMITS)
        .expect("startup fills the queue");
    std::thread::scope(|scope| {
        let writer = scope.spawn(|| logs.flush());
        ready
            .recv_timeout(Duration::from_secs(5))
            .expect("blocked sink");
        let mut peer = rollout.register(None).expect("fills the freed slot");
        // This request and the rollback run while the external writer is still blocked.
        peer.begin().expect("request").finish(Outcome::Success);
        rollout.rollback().expect("rollback");
        assert_eq!(rollout.status().phase, Phase::RolledBack);
        assert_eq!(read(&handle, "log_rejections_total{reason=\"full\"}"), 4);
        assert_eq!(read(&handle, "requests_total{handler=\"source\"}"), 1);
        release.send(()).expect("release");
        assert_eq!(writer.join().expect("writer"), 1);
        drop(peer);
    });
    // A disconnected receiver must never abort admission.
    drop(logs);
    let mut peer = rollout.register(None).expect("new member");
    peer.begin()
        .expect("A still available")
        .finish(Outcome::Success);
    drop(peer);
    assert_eq!(
        read(&handle, "log_rejections_total{reason=\"disconnected\"}"),
        4
    );
    assert_eq!(rollout.status().source.completed, 2);
}

#[test]
fn runtime_filter_and_queue_capacity_are_independent_of_routing() {
    let _guard = setup();
    let runtime = Runtime::new(Default::default());
    let (handle, mut logs) = Telemetry::register(&runtime).with_logging(0);
    eden_logger::init_from_value("none");
    let rollout = handle.rollout(OP, deadline(), LIMITS).expect("rollout");
    let mut member = rollout.register(None).expect("member");
    rollout.advance(&Wave::BlueGreen).expect("wave");
    assert_eq!(read(&handle, "log_rejections_total{reason=\"full\"}"), 0);
    eden_logger::init_from_value("warn");
    member.begin().expect("candidate").finish(Outcome::Failed);
    assert_eq!(rollout.status().phase, Phase::Paused);
    // Only the failure and automatic pause are warnings.
    assert_eq!(read(&handle, "log_rejections_total{reason=\"full\"}"), 2);
    assert_eq!(logs.flush(), 0);
    eden_logger::clear_filter();
}

#[test]
fn one_queue_preserves_assignments_across_a_busy_rollback() {
    let _guard = setup();
    let runtime = Runtime::new(Default::default());
    let (handle, mut logs) = Telemetry::register(&runtime).with_logging(2048);
    let (send, receive) = mpsc::channel();
    let _sink = eden_logger::register_sink::<LogFields, _>(move |record| {
        send.send(record.request).expect("host collector");
    })
    .expect("sink");

    let rollout = handle.rollout(OP, deadline(), LIMITS).expect("rollout");
    let mut members: Vec<_> = (0..256)
        .map(|_| rollout.register(None).expect("member"))
        .collect();
    let ids = members.iter().step_by(2).map(|m| m.id()).collect();
    rollout
        .advance(&Wave::Connections(ids))
        .expect("select half");
    let requests: Vec<_> = members
        .iter_mut()
        .map(|m| m.begin().expect("pin"))
        .collect();
    assert_eq!(rollout.status().in_flight, 256);
    rollout.rollback().expect("rollback with outstanding work");
    // Four threads finish the original guards after new admissions move to A.
    std::thread::scope(|scope| {
        let mut requests = requests.into_iter();
        for _ in 0..4 {
            let group: Vec<_> = requests.by_ref().take(64).collect();
            scope.spawn(move || {
                for (index, request) in group.into_iter().enumerate() {
                    let original = if index % 2 == 0 {
                        Handler::Candidate
                    } else {
                        Handler::Source
                    };
                    assert_eq!(request.handler(), original);
                    request.finish(Outcome::Success);
                }
            });
        }
    });
    for mut member in members {
        let next = member.begin().expect("next request");
        assert_eq!(next.handler(), Handler::Source);
        next.finish(Outcome::Success);
    }
    let status = rollout.status();
    assert_eq!((status.in_flight, status.live), (0, 0));
    assert_eq!(
        (status.source.completed, status.candidate.completed),
        (384, 128)
    );
    logs.flush();
    let events: Vec<_> = receive.try_iter().collect();
    for (handler, expected) in [("source", 384), ("candidate", 128)] {
        for code in ["LH120", "LH121"] {
            let count = events
                .iter()
                .filter(|e| e.code == code && e.value == handler)
                .count();
            assert_eq!(count, expected);
        }
        assert_eq!(
            read(&handle, &format!("requests_total{{handler=\"{handler}\"}}")),
            expected as u64
        );
    }
    assert_eq!(read(&handle, "log_rejections_total{reason=\"full\"}"), 0);
}

#[test]
fn group_control_codes_distinguish_a_stale_rollback() {
    use live_handoff::groups::Event;

    let _guard = setup();
    let runtime = Runtime::new(Default::default());
    let (handle, mut logs) = Telemetry::register(&runtime).with_logging(12);
    let (tx, rx) = mpsc::channel();
    let _sink = eden_logger::register_sink::<LogFields, _>(move |event| {
        tx.send(event.request).expect("collector");
    })
    .expect("host sink");
    let mut plan = handle.schedule([OP], 1).expect("schedule");
    assert_eq!(plan.start(), Some(OP));
    plan.record(OP, Event::BeginCommit).expect("commit");
    plan.record(OP, Event::Unconfirmed).expect("missing reply");
    assert!(plan.record(OP, Event::Restored).is_err());
    plan.record(OP, Event::Activated).expect("confirmed");
    assert!(rx.try_recv().is_err());
    assert_eq!(logs.flush(), 6);
    let got: Vec<_> = rx
        .try_iter()
        .map(|fields| {
            assert_eq!(fields.dimension, "step");
            assert!(fields.elapsed_ns.is_some());
            (fields.code, fields.value)
        })
        .collect();
    assert_eq!(
        got,
        [
            ("LH100", "group_plan"),
            ("LH100", "group_start"),
            ("LH100", "group_commit"),
            ("LH100", "group_unconfirmed"),
            ("LH101", "group_restored"),
            ("LH100", "group_activated")
        ]
    );
}
