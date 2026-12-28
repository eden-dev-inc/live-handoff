//! Exercise the public admission boundary with a fresh signer for each case.
#![cfg(feature = "management")]

use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
use live_handoff::management::{Action, Change, Coordinator, Error, Plan, Policy, Release};
use live_handoff::rollout::{Handler, Limits, Outcome, Phase, Refusal, Wave};
use std::fs::{self, DirBuilder, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const BYTES: &[u8] = b"synthetic candidate";
const WAIT: Duration = Duration::from_secs(10);

struct Fixture {
    dir: PathBuf,
    policy: Policy,
    plan: Plan,
    signature: [u8; 64],
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "managed-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .expect("private staging");
        let key = Ed25519KeyPair::generate().expect("ephemeral test key");
        let release = Release::describe(17, 3, 2, BYTES);
        let policy = Policy {
            service: 17,
            profile: 3,
            serving: 1,
            last_id: 10,
            max_bytes: BYTES.len() as u64,
            public_key: key.public_key().as_ref().try_into().expect("raw key"),
            limits: Limits {
                window: Duration::from_millis(20),
                min_samples: 1,
                max_error_bps: 0,
                max_latency: WAIT,
            },
        };
        let signature = key
            .sign(&release.signing_bytes())
            .as_ref()
            .try_into()
            .expect("Ed25519");
        let plan = Plan {
            id: 11,
            release,
            expires: Instant::now() + WAIT,
        };
        Self {
            dir,
            policy,
            plan,
            signature,
        }
    }

    fn control(&self) -> Coordinator<bool> {
        Coordinator::new(self.policy, &self.dir, |trusted: &bool, _, _| *trusted)
            .expect("coordinator")
    }

    fn empty(&self) -> bool {
        self.dir
            .read_dir()
            .expect("read directory")
            .next()
            .is_none()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

struct Unread;
impl io::Read for Unread {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        panic!("admission must run before reading the body")
    }
}

#[test]
fn reject_before_staging_without_affecting_the_owner() {
    let f = Fixture::new();
    let mut c = f.control();
    let p = f.plan;
    assert!(matches!(
        c.upload(&false, p, &f.signature, Unread),
        Err(Error::Denied)
    ));
    for id in [0, f.policy.last_id, u64::MAX] {
        assert!(matches!(
            c.upload(&true, Plan { id, ..p }, &f.signature, Unread),
            Err(Error::Stale)
        ));
    }
    let r = p.release;
    for release in [
        Release { service: 4, ..r },
        Release { profile: 4, ..r },
        Release { bytes: 0, ..r },
        Release {
            bytes: r.bytes + 1,
            ..r
        },
    ] {
        assert!(matches!(
            c.upload(&true, Plan { release, ..p }, &f.signature, Unread),
            Err(Error::Policy)
        ));
    }
    let old = Plan {
        release: Release { version: 1, ..r },
        ..p
    };
    assert!(matches!(
        c.upload(&true, old, &f.signature, Unread),
        Err(Error::Stale)
    ));
    let changed = Plan {
        release: Release { version: 3, ..r },
        ..p
    };
    assert!(matches!(
        c.upload(&true, changed, &f.signature, Unread),
        Err(Error::Signature)
    ));
    assert!(matches!(
        c.upload(&true, p, &[0; 64], Unread),
        Err(Error::Signature)
    ));
    for budget in [Duration::ZERO, f.policy.limits.window] {
        let short = Plan {
            expires: Instant::now() + budget,
            ..p
        };
        assert!(matches!(
            c.upload(&true, short, &f.signature, Unread),
            Err(Error::Rollout(Refusal::Configuration))
        ));
    }
    assert!(f.empty());
    assert!(c.history(&true).is_empty());
}

#[test]
fn source_work_does_not_retain_a_cancelled_upload() {
    let f = Fixture::new();
    let mut c = f.control();
    c.upload(&true, f.plan, &f.signature, BYTES)
        .expect("upload");
    let mut client = c.register(f.plan.id, None).expect("peer");
    let busy = client.begin().expect("source work");
    assert_eq!(busy.handler(), Handler::Source);
    c.rollback(&true, f.plan.id).expect("cancel");
    assert!(f.empty());
    assert!(matches!(
        c.advance(&true, f.plan.id, 0, &Wave::BlueGreen),
        Err(Error::State)
    ));
    busy.finish(Outcome::Success);
    let next = client.begin().expect("source remains available");
    assert_eq!(next.handler(), Handler::Source);
    next.finish(Outcome::Success);
}

#[test]
fn exact_bound_tamper_and_live_source() {
    let f = Fixture::new();
    let mut c = f.control();
    let p = f.plan;
    let mut altered = BYTES.to_vec();
    altered[1] ^= 1;
    for bad in [&BYTES[1..], &altered[..], b"synthetic candidate!"] {
        assert!(matches!(
            c.upload(&true, p, &f.signature, bad),
            Err(Error::Content)
        ));
        assert!(f.empty());
    }
    c.upload(&true, p, &f.signature, BYTES).expect("exact size");
    let mut client = c.register(p.id, None).expect("peer");
    assert!(matches!(
        c.advance(&true, p.id, 0, &Wave::BlueGreen),
        Err(Error::State)
    ));
    assert!(matches!(
        c.upload(&true, p, &f.signature, Unread),
        Err(Error::Stale)
    ));
    let next = Plan { id: p.id + 2, ..p };
    assert!(matches!(
        c.upload(&true, next, &f.signature, Unread),
        Err(Error::Busy)
    ));
    let file = f.dir.join("candidate");
    fs::set_permissions(&file, Permissions::from_mode(0o600)).expect("test owner");
    fs::write(&file, altered).expect("simulate local corruption");
    fs::set_permissions(&file, Permissions::from_mode(0o500)).expect("restore mode");
    assert!(matches!(c.prepare(&true, p.id, WAIT), Err(Error::Content)));
    let r = client.begin().expect("service still up");
    assert_eq!(r.handler(), Handler::Source);
    r.finish(Outcome::Success);
    c.rollback(&true, p.id).expect("cancel before startup");
    assert!(f.empty());
    assert!(matches!(
        c.upload(&true, next, &f.signature, Unread),
        Err(Error::Busy)
    ));
    drop(client);
    assert!(matches!(
        c.upload(&true, Plan { id: p.id + 1, ..p }, &f.signature, Unread),
        Err(Error::Stale)
    ));
    c.upload(&true, next, &f.signature, BYTES)
        .expect("fresh attempt");
    assert!(matches!(c.rollback(&true, p.id), Err(Error::Stale)));
    assert_eq!(
        c.status(&true, next.id).expect("fresh").routing.phase,
        Phase::Ready
    );
    drop(c);
    assert!(f.empty());
}

#[test]
fn private_single_writer_and_stale_files() {
    let f = Fixture::new();
    fs::set_permissions(&f.dir, Permissions::from_mode(0o755)).expect("mode");
    let open = || Coordinator::new(f.policy, &f.dir, |_: &(), _, _| true);
    assert!(matches!(open(), Err(Error::Directory)));
    fs::set_permissions(&f.dir, Permissions::from_mode(0o700)).expect("mode");
    let mut c = open().expect("first writer");
    assert!(open().is_err());
    let previous = f.dir.join("candidate");
    fs::write(&previous, b"retained").expect("previous file");
    assert!(matches!(
        c.upload(&(), f.plan, &f.signature, BYTES),
        Err(Error::Io(_))
    ));
    drop(c);
    assert_eq!(fs::read(&previous).expect("stale file"), b"retained");
}

#[test]
fn every_external_command_is_authorized_and_history_is_bounded() {
    let f = Fixture::new();
    let mut c = f.control();
    let p = f.plan;
    c.upload(&true, p, &f.signature, BYTES).expect("upload");
    let mut gate = c.upgrade(live_handoff::Connections::handoff());
    assert!(matches!(c.status(&false, p.id), Err(Error::Denied)));
    assert!(matches!(
        c.assignments(&false, p.id, None),
        Err(Error::Denied)
    ));
    assert!(matches!(c.prepare(&false, p.id, WAIT), Err(Error::Denied)));
    assert!(matches!(
        c.advance(&false, p.id, 0, &Wave::BlueGreen),
        Err(Error::Denied)
    ));
    assert!(matches!(c.pause(&false, p.id), Err(Error::Denied)));
    assert!(matches!(c.rollback(&false, p.id), Err(Error::Denied)));
    assert!(matches!(
        c.promote(&false, p.id, &mut gate, WAIT),
        Err(Error::Denied)
    ));
    assert!(matches!(c.confirm(&false, p.id, WAIT), Err(Error::Denied)));
    assert!(c.history(&false).is_empty());
    assert_eq!(c.history(&true).len(), 1);
    c.rollback(&true, p.id).expect("authorized");
    for id in (13..=79).step_by(2) {
        c.upload(&true, Plan { id, ..p }, &f.signature, BYTES)
            .expect("upload");
        c.rollback(&true, id).expect("cancel");
    }
    let history = c.history(&true);
    assert_eq!(history.len(), 64);
    assert_eq!(history[0].plan.id, 17);
    assert_eq!(
        (history[63].plan.id, history[63].change),
        (79, Change::RolledBack)
    );
    assert!(f.empty());
}

#[test]
fn authorization_lost_during_upload_removes_the_candidate() {
    let f = Fixture::new();
    let approved = std::sync::atomic::AtomicBool::new(true);
    let mut c = Coordinator::new(
        f.policy,
        &f.dir,
        |allowed: &std::sync::atomic::AtomicBool, _, action| {
            action == Action::Upload && allowed.swap(false, Ordering::AcqRel)
        },
    )
    .expect("create");
    assert!(matches!(
        c.upload(&approved, f.plan, &f.signature, BYTES),
        Err(Error::Denied)
    ));
    assert!(f.empty());
}

#[test]
fn acceptors_cannot_outlive_a_replaced_operation() {
    let f = Fixture::new();
    let mut c = f.control();
    c.upload(&true, f.plan, &f.signature, BYTES).expect("admit");
    let intake = c.acceptor(f.plan.id).expect("accept loop");
    c.rollback(&true, f.plan.id).expect("rollback");
    let next = Plan { id: 13, ..f.plan };
    assert!(matches!(
        c.upload(&true, next, &f.signature, Unread),
        Err(Error::Busy)
    ));
    let mut peer = intake.register(None).expect("local source");
    c.fence();
    assert!(peer.begin().is_err());
    assert!(intake.register(None).is_err());
    assert!(f.empty());
}

#[cfg(feature = "logging")]
#[test]
fn managed_observations_export_only_fixed_labels() {
    use live_handoff::telemetry::{LogFields, Telemetry, eden_logger, fast_telemetry::Runtime};
    use std::sync::mpsc;
    let f = Fixture::new();
    eden_logger::init(eden_logger::WriterConfig {
        target: eden_logger::LogTarget::StructuredSink,
        ..Default::default()
    });
    eden_logger::clear_filter();
    let (tx, rx) = mpsc::channel();
    let _sink = eden_logger::register_sink::<LogFields, _>(move |event| {
        assert!(!event.should_send_to_client());
        tx.send(event.request).expect("receiver");
    })
    .expect("sink");
    let runtime = Runtime::new(Default::default());
    let (metrics, mut logs) = Telemetry::register(&runtime).with_logging(64);
    let mut c = f.control().with_telemetry(&metrics);
    assert!(c.upload(&false, f.plan, &f.signature, Unread).is_err());
    c.upload(&true, f.plan, &f.signature, BYTES)
        .expect("upload");
    c.status(&true, f.plan.id).expect("query");
    c.rollback(&true, f.plan.id).expect("rollback");
    assert!(rx.try_recv().is_err());
    logs.flush();
    let events: Vec<_> = rx.try_iter().collect();
    for (code, value) in [
        ("LH101", "manage_upload"),
        ("LH100", "manage_upload"),
        ("LH100", "manage_inspect"),
        ("LH100", "manage_rollback"),
    ] {
        let fields = events
            .iter()
            .find(|e| e.code == code && e.value == value)
            .expect("missing management control");
        assert_eq!(fields.dimension, "step");
        assert!(fields.elapsed_ns.is_some());
    }
    let mut output = String::new();
    metrics.export_prometheus(&mut output);
    assert!(
        output
            .lines()
            .any(|line| line == r#"live_handoff_control_errors_total{step="manage_upload"} 1"#)
    );
    assert!(!output.contains("synthetic candidate"));
}
