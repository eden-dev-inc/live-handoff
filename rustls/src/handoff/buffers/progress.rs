//! Match known output provenance with the current write generation.
//! A sent prefix can leave a suffix of our request in the queue. A
//! deferred reply still has to include the entire update record.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Output {
    Application,
    Request,
    Reply,
    Unsupported,
}

pub(super) fn valid(kind: Output, pending: u64, write: u64, update_size: u64) -> bool {
    match kind {
        Output::Application => (pending == 0) | (write != 0),
        Output::Request => (pending != 0) & (write == 0),
        Output::Reply => (pending >= update_size) & (write == 0),
        Output::Unsupported => false,
    }
}
