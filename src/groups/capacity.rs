//! Check the queue cursor and the worker limit before incrementing either.
//! The two comparisons apply independently even at the largest input.

pub(super) fn allows(issued: u64, total: u64, active: u64, limit: u64) -> bool {
    (issued < total) & (active < limit)
}
