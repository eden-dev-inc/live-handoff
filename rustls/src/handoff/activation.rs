//! The successor's next action after one check on a staged connection.
//! Keep the decision independent of I/O so the exact function can be verified.

#[derive(Clone, Copy)]
pub(super) enum Check {
    Commit,
    SourceExit,
    Authorization,
}

pub(super) enum Decision {
    Refuse,
    WaitForExit,
    Reauthorize,
    Install,
}

/// No check can be skipped. Installation still has to succeed before serving.
pub(super) fn decide(check: Check, passed: bool) -> Decision {
    if !passed {
        return Decision::Refuse;
    }
    match check {
        Check::Commit => Decision::WaitForExit,
        Check::SourceExit => Decision::Reauthorize,
        Check::Authorization => Decision::Install,
    }
}
