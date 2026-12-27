//! Admission for one connection. Host observations and set lookups are inputs.

pub(super) enum Mode {
    Source,
    Rolling,
    Paused,
    Closed,
}

pub(super) enum Action {
    Busy,
    Closed,
    Source,
    Keep,
    Candidate,
}

/// A live request has priority over every change in rollout policy.
pub(super) fn decide(
    mode: Mode,
    busy: bool,
    by_id: bool,
    in_bucket: bool,
    in_group: bool,
) -> Action {
    if busy {
        return Action::Busy;
    }
    match mode {
        Mode::Closed => Action::Closed,
        Mode::Source => Action::Source,
        Mode::Paused => Action::Keep,
        Mode::Rolling if by_id || in_bucket || in_group => Action::Candidate,
        Mode::Rolling => Action::Source,
    }
}
