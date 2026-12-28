//! Reserve a strictly newer attempt and a forward release independently.

pub(super) fn allows(last_id: u64, id: u64, serving: u64, candidate: u64) -> bool {
    (last_id < id) & (serving < candidate)
}
