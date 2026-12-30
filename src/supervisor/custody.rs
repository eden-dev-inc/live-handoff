//! Route a sealed slot only after a verified report for the pending transfer.

use crate::Owner;

pub(super) enum Route {
    Closed,
    Original,
    Replacement,
}

pub(super) fn decide(exact: bool, released: bool, report: Owner) -> Route {
    if !exact {
        return Route::Closed;
    }
    match report {
        Owner::Source if !released => Route::Original,
        Owner::Successor if released => Route::Replacement,
        _ => Route::Closed,
    }
}
