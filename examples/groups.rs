//! Exercise the supervisor's decision log without transferring real sockets.
//! For live transfers see the TLS timing supervisor and its group barrier.

#[path = "common/host.rs"]
pub mod host;
use host::Host;
use live_handoff::Operation;
#[cfg(not(feature = "telemetry"))]
use live_handoff::groups::Schedule;
use live_handoff::groups::{Error, Event, Phase};

fn main() -> Result<(), Error> {
    let _host = Host::new("source");
    let roster = (1..=3).map(|id| Operation { id, profile: 1 });
    #[cfg(feature = "telemetry")]
    let mut plan = _host.metrics.schedule(roster, 2)?;
    #[cfg(not(feature = "telemetry"))]
    let mut plan = Schedule::new(roster, 2)?;

    let pending = plan.start().expect("first slot");
    let ready = plan.start().expect("second slot");
    assert_eq!(plan.record(pending, Event::BeginCommit)?, Phase::Committing);
    let uncertain = plan.record(pending, Event::Unconfirmed)?;
    let refused = plan.record(pending, Event::Restored);
    assert_eq!(refused, Err(Error::Phase));
    assert_eq!(plan.phase(pending)?, Phase::Unconfirmed);
    assert_eq!(plan.active(), 2);
    assert!(plan.start().is_none());
    println!("pending {uncertain:?} restore {refused:?}");

    // Simulate a verified activation, a separate pre-commit rollback and
    // finally the confirmed shutdown of both workers in the first group.
    plan.record(ready, Event::BeginCommit)?;
    let promoted = plan.record(ready, Event::Activated)?;
    let cancel = plan.start().expect("released slot");
    let restored = plan.record(cancel, Event::Restored)?;
    let stopped = plan.record(pending, Event::Stopped)?;
    assert!(plan.is_finished());
    println!("ready {promoted:?} cancel {restored:?} pending {stopped:?}");
    Ok(())
}
