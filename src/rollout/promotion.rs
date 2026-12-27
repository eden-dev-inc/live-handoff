//! Close admission before draining, then recheck every gate before transfer.

pub(super) enum Stage {
    Refuse,
    Seal,
    Promote,
}

pub(super) enum Action {
    WrongPhase,
    PartialWave,
    InFlight,
    Unhealthy,
    WrongOperation,
    Seal,
    Promote,
}

pub(super) fn decide(
    stage: Stage,
    live: bool,
    full: bool,
    idle: bool,
    healthy: bool,
    eligible: bool,
) -> Action {
    match stage {
        Stage::Refuse => Action::WrongPhase,
        _ if !live => Action::WrongPhase,
        _ if !full => Action::PartialWave,
        Stage::Promote if !idle => Action::InFlight,
        _ if !healthy => Action::Unhealthy,
        Stage::Seal => Action::Seal,
        Stage::Promote if !eligible => Action::WrongOperation,
        Stage::Promote => Action::Promote,
    }
}
