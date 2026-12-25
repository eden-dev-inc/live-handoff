//! Final confirmation policy for the two pending transfer states.
//! Keep this function free of I/O and effects. The controller holds the lock
//! while checking the operation and applying the resulting transition.

use crate::Owner;

pub(super) enum Decision {
    WrongOperation,
    RefuseSource,
    RollBack,
    Wait,
    Promote,
}

pub(super) fn decide(matches_operation: bool, unconfirmed: bool, owner: Owner) -> Decision {
    if !matches_operation {
        return Decision::WrongOperation;
    }
    match owner {
        Owner::Source if unconfirmed => Decision::RefuseSource,
        Owner::Source => Decision::RollBack,
        Owner::Unconfirmed => Decision::Wait,
        Owner::Successor => Decision::Promote,
    }
}
