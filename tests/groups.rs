//! Check the supervisor contract without reaching into the scheduler.

use live_handoff::Operation;
use live_handoff::groups::{Error, Event, Phase, Schedule};

fn op(id: u64) -> Operation {
    Operation { id, profile: 15 }
}

#[test]
fn invalid_rosters_and_reports_never_authorize_a_transfer() {
    for (ids, limit) in [
        (vec![], 1),
        (vec![op(1)], 0),
        (vec![op(0)], 1),
        (vec![Operation { id: 1, profile: 0 }], 1),
        (vec![op(1), op(1)], 2),
        (vec![op(3), op(1)], 2),
    ] {
        assert_eq!(Schedule::new(ids, limit).err(), Some(Error::Configuration));
    }
    let mut plan = Schedule::new([op(1), op(u64::MAX)], 2).expect("valid roster");
    assert_eq!(plan.phase(op(1)), Ok(Phase::Queued));
    assert_eq!(plan.record(op(1), Event::Stopped), Err(Error::Phase));
    assert_eq!(plan.start(), Some(op(1)));
    for other in [
        op(2),
        op(1 + (1 << 63)),
        Operation {
            id: 1,
            profile: 15 + (1 << 63),
        },
    ] {
        assert_eq!(
            plan.record(other, Event::BeginCommit),
            Err(Error::Operation)
        );
        assert_eq!(plan.phase(other), Err(Error::Operation));
    }
    assert_eq!(plan.record(op(1), Event::Activated), Err(Error::Phase));
    assert_eq!(plan.phase(op(1)), Ok(Phase::Preparing));
    assert_eq!(plan.record(op(1), Event::Restored), Ok(Phase::Restored));
    assert_eq!(plan.start(), Some(op(u64::MAX)));
    assert_eq!(plan.start(), None);
    assert_eq!(
        plan.record(op(u64::MAX), Event::Stopped),
        Ok(Phase::Stopped)
    );
    assert!(plan.is_finished());
}

#[test]
fn missing_confirmation_holds_only_its_own_slot() {
    let mut plan = Schedule::new((1..=5).map(op), 2).expect("valid roster");
    assert_eq!(plan.start(), Some(op(1)));
    assert_eq!(plan.start(), Some(op(2)));
    assert_eq!(plan.start(), None);
    assert_eq!(
        plan.record(op(1), Event::BeginCommit),
        Ok(Phase::Committing)
    );
    for _ in 0..2 {
        assert_eq!(
            plan.record(op(1), Event::Unconfirmed),
            Ok(Phase::Unconfirmed)
        );
        assert_eq!(plan.record(op(1), Event::Restored), Err(Error::Phase));
        assert_eq!(plan.active(), 2);
        assert_eq!(plan.start(), None);
    }
    for i in 2..=4 {
        if i > 2 {
            assert_eq!(plan.start(), Some(op(i)));
        }
        assert_eq!(
            plan.record(op(i), Event::BeginCommit),
            Ok(Phase::Committing)
        );
        assert_eq!(plan.record(op(i), Event::Restored), Err(Error::Phase));
        assert_eq!(plan.record(op(i), Event::Activated), Ok(Phase::Activated));
        assert_eq!(plan.phase(op(1)), Ok(Phase::Unconfirmed));
        assert_eq!(plan.active(), 1);
    }
    assert_eq!(plan.start(), Some(op(5)));
    assert_eq!(plan.record(op(5), Event::Restored), Ok(Phase::Restored));
    assert!(!plan.is_finished());
    assert_eq!(plan.record(op(1), Event::Activated), Ok(Phase::Activated));
    assert!(plan.is_finished());
    for id in 1..=5 {
        for report in [
            Event::BeginCommit,
            Event::Unconfirmed,
            Event::Activated,
            Event::Restored,
            Event::Stopped,
        ] {
            assert_eq!(plan.record(op(id), report), Err(Error::Phase));
        }
    }
    assert_eq!(plan.active(), 0);
    assert_eq!(plan.start(), None);
}

#[test]
fn verified_shutdown_releases_capacity_without_reopening() {
    let mut plan = Schedule::new([op(1), op(2)], 1).expect("serial");
    assert_eq!(plan.start(), Some(op(1)));
    plan.record(op(1), Event::BeginCommit).expect("commit");
    plan.record(op(1), Event::Unconfirmed)
        .expect("missing reply");
    assert_eq!(plan.start(), None);
    assert_eq!(plan.record(op(1), Event::Stopped), Ok(Phase::Stopped));
    assert_eq!(plan.start(), Some(op(2)));
    assert_eq!(plan.record(op(1), Event::Activated), Err(Error::Phase));
    assert_eq!(plan.record(op(1), Event::Restored), Err(Error::Phase));
    assert_eq!(plan.active(), 1);
}

#[test]
fn progress_and_ceiling_hold_for_different_completion_orders() {
    for limit in [1, 2, 4, 17, 128, usize::MAX] {
        let mut plan = Schedule::new((1..=100).map(op), limit).expect("plan");
        let mut open = Vec::new();
        let mut started = 0;
        while !plan.is_finished() {
            while let Some(operation) = plan.start() {
                started += 1;
                assert_eq!(operation.id, started);
                open.push(operation);
                assert_eq!(plan.active(), open.len());
                assert!(open.len() <= limit);
            }
            assert!(open.len() == limit || started == 100);
            let i = open.len() / 2;
            let operation = open.swap_remove(i);
            if operation.id % 2 == 0 {
                plan.record(operation, Event::Restored).expect("rollback");
            } else {
                plan.record(operation, Event::BeginCommit).expect("commit");
                plan.record(operation, Event::Activated).expect("ready");
            }
        }
        assert!(open.is_empty());
        assert_eq!(started, 100);
    }
}
