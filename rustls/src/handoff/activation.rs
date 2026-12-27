//! The next action for either worker, independent of the socket and process I/O.

#[derive(Clone, Copy)]
pub(super) enum Check {
    Commit,
    SourceExit,
    Authorization,
    Preflight,
    Stage,
    Resolve,
    Signal,
}

pub(super) enum Decision {
    Refuse,
    WaitForExit,
    Reauthorize,
    Install,
    KeepServing,
    Ready,
    Park,
    Resume,
    Relinquish,
    Unconfirmed,
    Complete,
}

/// For Resolve the input is the caller's intent to commit. Every other input
/// reports success of one effect. Even an unconfirmed signal is irreversible.
pub(super) fn decide(check: Check, passed: bool) -> Decision {
    match check {
        Check::Commit if passed => Decision::WaitForExit,
        Check::SourceExit if passed => Decision::Reauthorize,
        Check::Authorization if passed => Decision::Install,
        Check::Commit | Check::SourceExit | Check::Authorization => Decision::Refuse,
        Check::Preflight if passed => Decision::Ready,
        Check::Preflight => Decision::KeepServing,
        Check::Stage if passed => Decision::Park,
        Check::Stage => Decision::Resume,
        Check::Resolve if passed => Decision::Relinquish,
        Check::Resolve => Decision::Resume,
        Check::Signal if passed => Decision::Complete,
        Check::Signal => Decision::Unconfirmed,
    }
}
