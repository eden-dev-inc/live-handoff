//! Exercise boundaries independently of wall-clock scheduling. The external
//! application example uses the normal monotonic clock and real TCP traffic.

use super::*;
use Handler::{Candidate, Source};
use Outcome::{Failed, Success};
use std::time::Duration;

const RUN: Operation = Operation { id: 41, profile: 2 };
const FINAL: Operation = Operation { id: 42, profile: 2 };
const LIMITS: Limits = Limits {
    window: Duration::from_secs(30),
    min_samples: 2,
    max_error_bps: 0,
    max_latency: Duration::from_secs(10),
};

fn rollout() -> Rollout {
    Rollout::new(RUN, Instant::now() + Duration::from_secs(600), LIMITS).expect("valid approval")
}

fn elapse(r: &Rollout, windows: u32) {
    lock(&r.state).observations.elapse(windows);
}

fn exchange(peer: &mut Member, expected: Handler) {
    let request = peer.begin().expect("admit peer");
    assert_eq!(request.handler(), expected);
    request.finish(Success);
}

fn healthy(r: &Rollout, peer: &mut Member) {
    exchange(peer, Candidate);
    exchange(peer, Candidate);
    elapse(r, 1);
    assert_eq!(r.status().health, Health::Healthy);
}

#[test]
#[cfg(feature = "management")]
fn worker_exit_fences_sealed_transfers_but_cannot_revoke_a_restored_source() {
    let r = rollout();
    let mut peer = r.register(None).expect("peer");
    r.advance(&Wave::BlueGreen).expect("all");
    healthy(&r, &mut peer);
    let held = peer.begin().expect("active candidate");
    r.seal().expect("seal");
    assert_eq!(r.promote(FINAL), Err(Refusal::InFlight));
    assert!(r.candidate_busy());
    r.candidate_exited();
    assert_eq!(r.status().phase, Phase::Fenced);
    held.finish(Failed);
    assert!(!r.candidate_busy());
    assert!(r.promote(FINAL).is_err());

    let r = rollout();
    let mut peer = r.register(None).expect("source");
    r.rollback().expect("restore");
    let held = peer.begin().expect("still serving");
    assert!(!r.candidate_busy());
    r.candidate_exited();
    held.finish(Success);
    assert_eq!(r.status().phase, Phase::RolledBack);
    exchange(&mut peer, Source);
}

#[test]
fn invalid_inputs_never_start_a_wave() {
    let until = Instant::now() + Duration::from_secs(120);
    for bad in [
        Limits {
            window: Duration::ZERO,
            ..LIMITS
        },
        Limits {
            min_samples: 0,
            ..LIMITS
        },
        Limits {
            max_error_bps: 10_000,
            ..LIMITS
        },
        Limits {
            max_latency: Duration::ZERO,
            ..LIMITS
        },
    ] {
        assert!(matches!(
            Rollout::new(RUN, until, bad),
            Err(Refusal::Configuration)
        ));
    }
    assert!(Rollout::new(RUN, Instant::now(), LIMITS).is_err());
    assert!(Rollout::new(Operation { id: 0, ..RUN }, until, LIMITS).is_err());
    assert!(Rollout::new(Operation { profile: 0, ..RUN }, until, LIMITS).is_err());
    let r = rollout();
    for wave in [
        Wave::Canary(0),
        Wave::Canary(101),
        Wave::Connections(BTreeSet::new()),
    ] {
        assert_eq!(r.preview(&wave), Err(Refusal::Selection));
        assert_eq!(r.advance(&wave), Err(Refusal::Selection));
    }
    assert!(r.seal().is_err());
    assert_eq!(r.status().phase, Phase::Ready);
}

#[test]
fn busy_connections_keep_their_handler_across_shared_changes() {
    let r = rollout();
    let mut slow = r.register(None).expect("slow connection");
    let mut fast = r.register(Some(Group(2))).expect("fast connection");
    let (first, second) = (slow.id(), fast.id());
    let held = slow.begin().expect("open request");
    r.advance(&Wave::Connections([second].into()))
        .expect("select fast only");
    let other = fast.begin().expect("independent request");
    assert_eq!((held.handler(), other.handler()), (Source, Candidate));
    for id in [first, second] {
        assert_eq!(lock(&r.state).admit(id), Err(Refusal::InFlight));
    }
    let proposed = r.preview(&Wave::BlueGreen).expect("future assignments");
    assert!(
        proposed
            .iter()
            .all(|a| a.in_flight && a.next == Some(Candidate))
    );
    assert_eq!(proposed[0].current, Source);
    other.finish(Failed);
    assert_eq!(r.status().phase, Phase::Paused);
    let candidate = fast.begin().expect("pause keeps the current handler");
    r.rollback().expect("return future work to source");
    assert_eq!(lock(&r.state).admit(second), Err(Refusal::InFlight));
    assert_eq!((held.handler(), candidate.handler()), (Source, Candidate));
    candidate.finish(Success);
    exchange(&mut fast, Source);
    assert_eq!(r.status().in_flight, 1);
    held.finish(Success);
    assert_eq!(r.status().in_flight, 0);
}

#[test]
fn closed_admission_preserves_busy_precedence_and_limits_previews() {
    let r = rollout();
    let mut slow = r.register(None).expect("slow connection");
    let mut fast = r.register(None).expect("fast connection");
    let id = slow.id();
    let held = slow.begin().expect("open request");
    r.advance(&Wave::Canary(100))
        .expect("all future boundaries");
    healthy(&r, &mut fast);
    r.seal().expect("healthy full selection");
    assert!(r.assignments().iter().all(|a| a.next.is_none()));
    assert_eq!(lock(&r.state).admit(id), Err(Refusal::InFlight));
    assert!(matches!(fast.begin(), Err(Refusal::Phase(Phase::Sealed))));
    assert_eq!(held.handler(), Source);
    held.finish(Success);
    assert_eq!(lock(&r.state).admit(id), Err(Refusal::Phase(Phase::Sealed)));
}

#[test]
fn routing_variants_match_the_proof_tags() {
    use routing::{Action, Mode};
    assert_eq!(
        [Mode::Source, Mode::Rolling, Mode::Paused, Mode::Closed].map(|x| x as usize),
        [0, 1, 2, 3]
    );
    assert_eq!(
        [
            Action::Busy,
            Action::Closed,
            Action::Source,
            Action::Keep,
            Action::Candidate
        ]
        .map(|x| x as usize),
        [0, 1, 2, 3, 4]
    );
}

#[test]
fn independent_boundaries_across_4096_registrations() {
    let r = rollout();
    let mut peers: Vec<_> = (0..4096)
        .map(|_| r.register(None).expect("admit connection"))
        .collect();
    let (first, rest) = peers.split_at_mut(1);
    let request = first[0].begin().expect("admit request");
    let expected = r.preview(&Wave::BlueGreen).expect("preview wave");
    assert!(expected.iter().all(|a| a.next == Some(Candidate)));
    assert_eq!(r.status().phase, Phase::Ready);
    assert!(r.assignments().iter().all(|a| a.next == Some(Source)));
    r.advance(&Wave::BlueGreen).expect("authorize wave");
    assert_eq!(r.assignments(), expected);
    std::thread::scope(|scope| {
        for slice in rest.chunks_mut(512) {
            scope.spawn(move || {
                for peer in slice {
                    exchange(peer, Candidate);
                }
            });
        }
    });
    let status = r.status();
    assert_eq!((status.in_flight, status.candidate.completed), (1, 4095));
    assert_eq!(request.handler(), Source);
    request.finish(Success);
    exchange(&mut first[0], Candidate);
    drop(peers);
    assert_eq!((r.status().live, r.status().candidate.completed), (0, 4096));
}

#[test]
fn canary_is_sticky_additive_and_covers_future_arrivals() {
    let r = rollout();
    let mut initial: Vec<_> = (0..100)
        .map(|_| r.register(None).expect("admit connection"))
        .collect();
    let preview = r.preview(&Wave::Canary(7)).expect("preview canary");
    let selected: Vec<_> = preview
        .iter()
        .filter(|a| a.next == Some(Candidate))
        .map(|a| a.id)
        .collect();
    assert_eq!(selected.len(), 7);
    r.advance(&Wave::Canary(7)).expect("authorize wave");
    assert_eq!(r.assignments(), preview);
    for peer in &mut initial {
        let handler = if selected.contains(&peer.id()) {
            Candidate
        } else {
            Source
        };
        exchange(peer, handler);
        exchange(peer, handler);
    }
    assert_eq!(r.seal(), Err(Refusal::PartialWave));
    assert_eq!(r.advance(&Wave::Canary(6)), Err(Refusal::Selection));
    let arrivals: Vec<_> = (0..100)
        .map(|_| r.register(None).expect("admit connection"))
        .collect();
    let members = || {
        r.assignments()
            .into_iter()
            .filter(|a| a.next == Some(Candidate))
            .map(|a| a.id)
            .collect::<BTreeSet<_>>()
    };
    let first = members();
    assert_eq!(first.len(), 14);
    elapse(&r, 1);
    r.advance(&Wave::Canary(50)).expect("authorize wave");
    assert!(first.is_subset(&members()));
    assert_eq!(members().len(), 100);
    drop(arrivals);
    assert_eq!(members().len(), 50);
}

#[test]
fn paused_assignments_freeze_and_direct_ids_never_follow_a_reconnect() {
    let r = rollout();
    let group = Group(8);
    let mut one = r.register(Some(group)).expect("verified peer");
    let mut two = r.register(Some(group)).expect("verified peer");
    let mut other = r.register(None).expect("admit connection");
    let old = other.id();
    r.advance(&Wave::Group(group)).expect("authorize wave");
    exchange(&mut one, Candidate);
    exchange(&mut other, Source);
    r.pause().expect("hold assignments");
    let mut later = r.register(Some(group)).expect("verified peer");
    exchange(&mut two, Source);
    exchange(&mut later, Source);
    healthy(&r, &mut one);
    assert_eq!(r.status().phase, Phase::Paused);
    let direct = Wave::Connections([other.id()].into());
    assert!(
        r.preview(&direct)
            .expect("live selection")
            .iter()
            .all(|a| a.next == Some(Candidate))
    );
    drop(other);
    let mut new = r.register(None).expect("admit connection");
    assert_ne!(new.id(), old);
    assert_eq!(
        r.advance(&Wave::Connections([new.id(), old].into())),
        Err(Refusal::Selection)
    );
    assert_eq!(r.status().phase, Phase::Paused);
    r.advance(&Wave::Group(group)).expect("authorize wave");
    exchange(&mut later, Candidate);
    exchange(&mut two, Candidate);
    exchange(&mut new, Source);
    let mut group_arrival = r.register(Some(group)).expect("verified peer");
    exchange(&mut group_arrival, Candidate);
    elapse(&r, 1);
    r.advance(&Wave::Connections([new.id()].into()))
        .expect("authorize wave");
    exchange(&mut new, Candidate);
    drop(new);
    exchange(&mut r.register(None).expect("admit connection"), Source);
}

#[test]
fn rollback_and_expiry_only_affect_future_requests() {
    for expires in [false, true] {
        let r = rollout();
        let mut a = r.register(None).expect("admit connection");
        let mut b = r.register(None).expect("admit connection");
        r.advance(&Wave::BlueGreen).expect("authorize wave");
        let pinned = a.begin().expect("admit request");
        if expires {
            lock(&r.state).expires = Instant::now();
        } else {
            r.rollback().expect("restore A");
        }
        exchange(&mut b, Source);
        assert_eq!(pinned.handler(), Candidate);
        pinned.finish(Success);
        exchange(&mut a, Source);
        assert!(r.advance(&Wave::BlueGreen).is_err());
        let s = r.status();
        assert_eq!(
            s.phase,
            if expires {
                Phase::Expired
            } else {
                Phase::RolledBack
            }
        );
        assert_eq!(
            (s.source.completed, s.candidate.completed, s.in_flight),
            (2, 1, 0)
        );
        r.fence();
        assert!(a.begin().is_err());
        assert!(r.register(None).is_err());
    }
}

#[test]
fn abandoned_exchange_is_not_retried_or_admitted_again() {
    let r = rollout();
    let mut a = r.register(None).expect("admit connection");
    let mut b = r.register(None).expect("admit connection");
    r.advance(&Wave::BlueGreen).expect("authorize wave");
    drop(a.begin().expect("admit request"));
    assert!(matches!(a.begin(), Err(Refusal::Disconnected)));
    assert_eq!((r.status().candidate.failed, r.status().live), (1, 1));
    assert_eq!(r.status().phase, Phase::Paused);
    exchange(&mut b, Source);
    r.rollback().expect("restore A");
    assert!(matches!(a.begin(), Err(Refusal::Disconnected)));
}

#[test]
fn a_prior_wave_cannot_qualify_the_next_one() {
    let r = rollout();
    let mut a = r.register(None).expect("admit connection");
    let mut b = r.register(None).expect("admit connection");
    r.advance(&Wave::Connections([a.id(), b.id()].into()))
        .expect("authorize wave");
    let late = b.begin().expect("admit request");
    healthy(&r, &mut a);
    r.advance(&Wave::BlueGreen).expect("authorize wave");
    late.finish(Success);
    exchange(&mut a, Candidate);
    assert_eq!(r.seal(), Err(Refusal::Health(Health::WarmingUp)));
    elapse(&r, 1);
    assert_eq!(r.status().previous.expect("last window").completed, 1);
    assert_eq!(r.status().phase, Phase::Paused);
    assert_eq!(
        r.advance(&Wave::BlueGreen),
        Err(Refusal::Health(Health::InsufficientSamples))
    );
    healthy(&r, &mut a);
    elapse(&r, 2);
    assert_eq!(r.status().health, Health::InsufficientSamples);
    assert!(r.advance(&Wave::BlueGreen).is_err());
}

#[test]
fn limit_breaches_stop_expansion_until_fresh_evidence_and_explicit_advance() {
    for slow in [true, false] {
        let r = rollout();
        let mut peer = r.register(None).expect("admit connection");
        r.advance(&Wave::BlueGreen).expect("authorize wave");
        healthy(&r, &mut peer);
        let mut request = peer.begin().expect("admit peer");
        if slow {
            request.started -= LIMITS.max_latency;
            request.started -= Duration::from_millis(1);
        }
        request.finish(if slow { Success } else { Failed });
        let issue = if slow {
            Health::LatencyLimit
        } else {
            Health::ErrorLimit
        };
        assert_eq!(r.advance(&Wave::BlueGreen), Err(Refusal::Health(issue)));
        assert_eq!(r.status().phase, Phase::Paused);
        exchange(&mut r.register(None).expect("admit connection"), Source);
        elapse(&r, 1);
        assert_eq!(r.status().health, issue);
        healthy(&r, &mut peer);
        assert_eq!(r.status().phase, Phase::Paused);
        r.advance(&Wave::BlueGreen).expect("authorize wave");
        assert_eq!(r.status().phase, Phase::Rolling);
    }
}

fn sealed() -> (Rollout, Member) {
    let r = rollout();
    let mut peer = r.register(None).expect("admit connection");
    r.advance(&Wave::BlueGreen).expect("authorize wave");
    healthy(&r, &mut peer);
    r.seal().expect("seal admission");
    (r, peer)
}

#[test]
fn final_transfer_waits_for_requests_and_matches_the_exact_decision() {
    let r = rollout();
    let mut peer = r.register(None).expect("admit connection");
    r.advance(&Wave::BlueGreen).expect("authorize wave");
    healthy(&r, &mut peer);
    let current = peer.begin().expect("admit peer");
    r.seal().expect("seal admission");
    assert_eq!(r.promote(FINAL), Err(Refusal::InFlight));
    current.finish(Success);
    assert_eq!(r.promote(RUN), Err(Refusal::Operation));
    assert_eq!(
        r.promote(Operation {
            profile: 8,
            ..FINAL
        }),
        Err(Refusal::Operation)
    );
    r.promote(FINAL).expect("begin transfer");
    assert!(peer.begin().is_err());
    assert!(r.rollback().is_err());
    lock(&r.state).expires = Instant::now();
    assert_eq!(r.confirm(RUN, Owner::Successor), Err(Refusal::Operation));
    r.confirm(FINAL, Owner::Unconfirmed)
        .expect("reconcile outcome");
    assert!(r.confirm(FINAL, Owner::Source).is_err());
    assert!(r.register(None).is_err());
    assert_eq!(r.status().phase, Phase::Unconfirmed(FINAL));
    r.confirm(FINAL, Owner::Successor)
        .expect("reconcile outcome");
    assert_eq!(r.status().phase, Phase::Promoted(FINAL));
    assert!(peer.begin().is_err());
    assert!(r.rollback().is_err());
}

#[test]
fn uncertain_transfer_stays_closed_and_verified_precommit_abort_can_resume() {
    let (r, mut peer) = sealed();
    r.promote(FINAL).expect("begin transfer");
    r.fence();
    assert!(r.confirm(FINAL, Owner::Source).is_err());
    assert!(peer.begin().is_err());
    let (r, mut peer) = sealed();
    r.promote(FINAL).expect("begin transfer");
    r.confirm(FINAL, Owner::Source).expect("reconcile outcome");
    exchange(&mut peer, Source);
}

#[test]
fn stale_and_repeated_confirmations_cannot_reopen_the_source() {
    let (r, mut peer) = sealed();
    r.promote(FINAL).expect("begin transfer");
    let other_profile = Operation {
        profile: 3,
        ..FINAL
    };
    for phase in [Phase::Promoting(FINAL), Phase::Unconfirmed(FINAL)] {
        for stale in [RUN, other_profile] {
            for owner in [Owner::Source, Owner::Unconfirmed, Owner::Successor] {
                assert_eq!(r.confirm(stale, owner), Err(Refusal::Operation));
                assert_eq!(r.status().phase, phase);
                assert!(peer.begin().is_err());
            }
        }
        r.confirm(FINAL, Owner::Unconfirmed).expect("still pending");
    }
    let pending = Phase::Unconfirmed(FINAL);
    assert_eq!(
        r.confirm(FINAL, Owner::Source),
        Err(Refusal::Phase(pending))
    );
    assert_eq!(r.rollback(), Err(Refusal::Phase(pending)));
    assert!(peer.begin().is_err());
    r.confirm(FINAL, Owner::Successor)
        .expect("exact acknowledgement");
    let promoted = Phase::Promoted(FINAL);
    assert_eq!(
        r.confirm(FINAL, Owner::Successor),
        Err(Refusal::Phase(promoted))
    );
    assert_eq!(
        r.confirm(FINAL, Owner::Source),
        Err(Refusal::Phase(promoted))
    );
    assert_eq!(r.status().phase, promoted);
    assert!(peer.begin().is_err());
}

#[test]
fn final_identity_uses_both_full_width_fields_after_fencing() {
    let root = Operation {
        id: 1,
        profile: u64::MAX,
    };
    let final_op = Operation {
        id: (1 << 63) | 1,
        ..root
    };
    let r = Rollout::new(root, Instant::now() + Duration::from_secs(600), LIMITS)
        .expect("valid approval");
    let mut peer = r.register(None).expect("admit connection");
    r.advance(&Wave::BlueGreen).expect("full wave");
    healthy(&r, &mut peer);
    assert_eq!(r.promote(final_op), Err(Refusal::Phase(Phase::Rolling)));
    r.seal().expect("healthy full wave");
    let other = Operation {
        profile: final_op.profile >> 1,
        ..final_op
    };
    assert_eq!(r.promote(other), Err(Refusal::Operation));
    r.promote(final_op)
        .expect("new operation crosses the signed boundary");
    r.fence();
    for stale in [
        root,
        other,
        Operation {
            id: u64::MAX,
            ..root
        },
    ] {
        assert_eq!(r.confirm(stale, Owner::Successor), Err(Refusal::Operation));
        r.fence();
        assert_eq!(r.status().phase, Phase::Unconfirmed(final_op));
        assert!(r.confirm(final_op, Owner::Source).is_err());
        assert!(peer.begin().is_err());
    }
    r.confirm(final_op, Owner::Successor)
        .expect("exact successor");
    r.fence();
    assert_eq!(r.status().phase, Phase::Promoted(final_op));
}

#[test]
fn an_identifier_at_the_limit_cannot_wrap_to_a_new_transfer() {
    let root = Operation {
        id: u64::MAX,
        ..RUN
    };
    let r = Rollout::new(root, Instant::now() + Duration::from_secs(600), LIMITS)
        .expect("valid approval");
    let mut peer = r.register(None).expect("admit connection");
    r.advance(&Wave::BlueGreen).expect("full wave");
    healthy(&r, &mut peer);
    r.seal().expect("healthy full wave");
    for id in [0, 1, u64::MAX - 1, u64::MAX] {
        assert_eq!(r.promote(Operation { id, ..root }), Err(Refusal::Operation));
        assert_eq!(r.status().phase, Phase::Sealed);
    }
    r.rollback().expect("pre-transfer cancellation");
    exchange(&mut peer, Source);
}

#[test]
fn transfer_variants_match_the_proof_tags() {
    use identity::Rule;
    use promotion::{Action, Stage};
    assert_eq!([Rule::Exact, Rule::Newer].map(|x| x as usize), [0, 1]);
    assert_eq!(
        [Stage::Refuse, Stage::Seal, Stage::Promote].map(|x| x as usize),
        [0, 1, 2]
    );
    assert_eq!(
        [
            Action::WrongPhase,
            Action::PartialWave,
            Action::InFlight,
            Action::Unhealthy,
            Action::WrongOperation,
            Action::Seal,
            Action::Promote
        ]
        .map(|x| x as usize),
        [0, 1, 2, 3, 4, 5, 6]
    );
    assert_eq!(
        [Owner::Source, Owner::Unconfirmed, Owner::Successor].map(|x| x as usize),
        [0, 1, 2]
    );
    assert_eq!(
        [
            Decision::WrongOperation,
            Decision::RefuseSource,
            Decision::RollBack,
            Decision::Wait,
            Decision::Promote
        ]
        .map(|x| x as usize),
        [0, 1, 2, 3, 4]
    );
}

#[test]
fn sealing_does_not_extend_the_approval_or_observations() {
    let (r, mut peer) = sealed();
    lock(&r.state).expires = Instant::now();
    assert_eq!(r.promote(FINAL), Err(Refusal::Phase(Phase::SealedExpired)));
    assert!(peer.begin().is_err());
    r.rollback().expect("restore A");
    exchange(&mut peer, Source);
    let (r, _) = sealed();
    elapse(&r, 2);
    assert_eq!(
        r.promote(FINAL),
        Err(Refusal::Health(Health::InsufficientSamples))
    );
}

#[test]
fn skipping_idle_windows_matches_polling_at_the_boundaries() {
    let start = Instant::now();
    let window = Duration::from_secs(10);
    let limits = Limits { window, ..LIMITS };
    for poll in [false, true] {
        let mut observations = Observations::new(limits, start);
        let time = |s| start + Duration::from_secs(s);
        observations.rotate(time(1));
        observations.current.record(Success, Duration::ZERO);
        if poll {
            observations.rotate(time(20));
        }
        for at in [25, 31] {
            observations.rotate(time(at));
            observations.current.record(Success, Duration::ZERO);
        }
        observations.rotate(time(36));
        assert_eq!(observations.health(), Health::InsufficientSamples);
        assert_eq!(observations.previous.expect("20s to 30s").completed, 1);
        assert_eq!(observations.current.completed, 1);
        observations.rotate(time(40));
        assert_eq!(observations.previous.expect("30s to 40s").completed, 1);
        assert_eq!(observations.current.completed, 0);
    }
}

#[test]
fn subsecond_windows_and_exact_thresholds_do_not_round_up() {
    let start = Instant::now();
    let window = Duration::from_millis(125);
    let limits = Limits {
        window,
        max_error_bps: 2500,
        ..LIMITS
    };
    let mut samples = Observations::new(limits, start);
    let edge = start + window * 9;
    samples.rotate(edge - Duration::from_nanos(1));
    for outcome in [Success, Success, Success, Failed] {
        samples.current.record(outcome, limits.max_latency);
    }
    samples.rotate(edge);
    assert_eq!(samples.health(), Health::Healthy);
    samples.current.record(Failed, Duration::ZERO);
    assert_eq!(samples.health(), Health::ErrorLimit);
    samples
        .current
        .record(Success, limits.max_latency + Duration::from_nanos(1));
    assert_eq!(samples.health(), Health::LatencyLimit);
}

#[cfg(feature = "telemetry")]
#[test]
fn telemetry_counts_changes_once_even_when_calls_repeat() -> Result<(), Refusal> {
    use crate::telemetry::{Telemetry, fast_telemetry::Runtime};
    let runtime = Runtime::new(Default::default());
    let metrics = Telemetry::register(&runtime);
    let until = Instant::now() + Duration::from_secs(600);
    assert!(matches!(
        metrics.rollout(RUN, Instant::now(), LIMITS),
        Err(Refusal::Configuration)
    ));
    let start = || metrics.rollout(RUN, until, LIMITS);
    let manual = start()?;
    manual.advance(&Wave::BlueGreen)?;
    manual.pause()?;
    manual.pause()?;
    manual.fence();
    manual.fence();

    let idle = start()?;
    idle.advance(&Wave::Canary(10))?;
    elapse(&idle, 1);
    assert_eq!(idle.status().phase, Phase::Paused);
    idle.pause()?;

    let slow = start()?;
    slow.advance(&Wave::BlueGreen)?;
    let mut peer = slow.register(None)?;
    let mut request = peer.begin()?;
    request.started -= LIMITS.max_latency + Duration::from_secs(1);
    request.finish(Success);
    assert_eq!(slow.status().phase, Phase::Paused);

    let failed = start()?;
    failed.advance(&Wave::BlueGreen)?;
    failed.register(None)?.begin()?.finish(Failed);
    assert_eq!(failed.status().phase, Phase::Paused);
    lock(&failed.state).expires = Instant::now();
    assert_eq!(failed.status().phase, Phase::Expired);

    let sealed = start()?;
    sealed.advance(&Wave::BlueGreen)?;
    healthy(&sealed, &mut sealed.register(None)?);
    sealed.seal()?;
    lock(&sealed.state).expires = Instant::now();
    for _ in 0..2 {
        assert_eq!(sealed.status().phase, Phase::SealedExpired);
    }
    sealed.rollback()?;

    let success = start()?;
    success.advance(&Wave::BlueGreen)?;
    healthy(&success, &mut success.register(None)?);
    success.seal()?;
    success.promote(FINAL)?;
    success.confirm(FINAL, Owner::Unconfirmed)?;
    success.confirm(FINAL, Owner::Unconfirmed)?;
    success.confirm(FINAL, Owner::Successor)?;
    assert_eq!(success.status().phase, Phase::Promoted(FINAL));

    let mut text = String::new();
    metrics.export_prometheus(&mut text);
    for event in [
        "manual_pause",
        "fenced",
        "error_pause",
        "expired",
        "sample_pause",
        "latency_pause",
        "sealed",
        "sealed_expired",
        "rollback",
        "promoting",
        "unconfirmed",
        "promoted",
    ] {
        let count = if event == "sealed" { 2 } else { 1 };
        let line = format!("live_handoff_transitions_total{{transition=\"{event}\"}} {count}");
        assert!(text.lines().any(|s| s == line), "missing {event}");
    }
    assert!(text.contains("live_handoff_refusals_total{reason=\"configuration\"} 1\n"));
    Ok(())
}

#[cfg(feature = "telemetry")]
#[test]
fn refusal_metrics_identify_the_exact_failed_decision() -> Result<(), Refusal> {
    use crate::telemetry::{Telemetry, fast_telemetry::Runtime};
    let runtime = Runtime::new(Default::default());
    let metrics = Telemetry::register(&runtime);
    let start = || metrics.rollout(RUN, Instant::now() + Duration::from_secs(600), LIMITS);
    let partial = start()?;
    assert_eq!(partial.advance(&Wave::Canary(0)), Err(Refusal::Selection));
    partial.advance(&Wave::Canary(1))?;
    assert_eq!(partial.seal(), Err(Refusal::PartialWave));
    assert!(matches!(
        partial.advance(&Wave::BlueGreen),
        Err(Refusal::Health(_))
    ));
    partial.rollback()?;
    assert!(matches!(partial.pause(), Err(Refusal::Phase(_))));
    let mut abandoned = partial.register(None)?;
    drop(abandoned.begin()?);
    assert!(matches!(abandoned.begin(), Err(Refusal::Disconnected)));
    // Exercise the real checked increment at its terminal boundary.
    lock(&partial.state).serial = u64::MAX;
    assert!(matches!(partial.register(None), Err(Refusal::Exhausted)));

    let ready = start()?;
    let mut peer = ready.register(None)?;
    ready.advance(&Wave::BlueGreen)?;
    healthy(&ready, &mut peer);
    let request = peer.begin()?;
    ready.seal()?;
    assert_eq!(ready.promote(FINAL), Err(Refusal::InFlight));
    request.finish(Success);
    assert_eq!(ready.promote(RUN), Err(Refusal::Operation));
    ready.promote(FINAL)?;
    ready.fence();
    assert_eq!(ready.status().phase, Phase::Unconfirmed(FINAL));
    assert!(matches!(
        metrics.rollout(RUN, Instant::now(), LIMITS),
        Err(Refusal::Configuration)
    ));

    let mut output = String::new();
    metrics.export_prometheus(&mut output);
    for reason in [
        "configuration",
        "selection",
        "phase",
        "health",
        "partial_wave",
        "in_flight",
        "operation",
        "disconnected",
        "exhausted",
    ] {
        assert!(
            output
                .lines()
                .any(|s| s == format!("live_handoff_refusals_total{{reason=\"{reason}\"}} 1")),
            "missing or duplicated {reason}"
        );
    }
    Ok(())
}
