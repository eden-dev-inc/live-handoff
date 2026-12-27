//! Match both unsigned operation fields. Promotion requires a later ID.
//! Reconciliation accepts only the exact operation already in progress.

pub(super) enum Rule {
    Exact,
    Newer,
}

pub(super) fn decide(
    rule: Rule,
    expected_id: u64,
    expected_profile: u64,
    offered_id: u64,
    offered_profile: u64,
) -> bool {
    let id_ok = match rule {
        Rule::Exact => offered_id == expected_id,
        Rule::Newer => offered_id > expected_id,
    };
    id_ok & (offered_profile == expected_profile)
}
