//! Independent, inclusive byte caps for one buffered handoff. The queue
//! lengths and limits fit in u64 on the supported 64-bit target.

pub(super) fn fits(
    fragment: u64,
    plaintext: u64,
    output: u64,
    fragment_limit: u64,
    plaintext_limit: u64,
    output_limit: u64,
) -> bool {
    (fragment <= fragment_limit) & (plaintext <= plaintext_limit) & (output <= output_limit)
}
