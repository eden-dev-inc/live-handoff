# Bound three TLS queues

The [byte limit decision](../../rustls/src/handoff/buffers/limits.rs) accepts a transfer only if **every** count fits its own inclusive cap. A smaller output queue cannot compensate for extra unread plaintext. The same predicate checks the requested profile, compares the source's measurements with that profile and bounds the receiver's decoded counts before allocation.

| Bytes | Maximum for this profile | At the boundary |
| --- | ---: | --- |
| Incomplete record, including header bytes | 16,644 | One byte short of the largest complete record |
| Unread plaintext | 16,384 | One application record |
| Unsent TLS output | 65,536 | Includes an eligible deferred update reply |

A zero cap requires an empty queue. All three caps default to zero. The [worker guide](../../docs/tls.md) describes when to opt into a buffered profile. A complete record, unknown output or a failed authorization check can still disqualify a transfer within budget.

## What Lean checks

[The specification](Spec.lean) quantifies over six unsigned 64-bit values. [The proof](Proof.lean) checks termination, argument validity and the return value of the captured Rust function. It proves admission exactly when each natural byte count is at most its own cap and proves all three equalities can hold at once. The decision does not sum untrusted lengths. The compiler's unsigned temporary writes are checked before the comparisons.

The [caller](../../rustls/src/handoff/buffers.rs) supplies the counts and the appropriate caps. Converting a length from `usize` to `u64` preserves the value on the supported 64-bit target. The proof assumes accurate measurements and correct wiring. It does not verify record parsing, queue copies, allocation, encryption or OS I/O. [The embedded tests](../../rustls/src/handoff/buffers/test.rs) exercise those buffer boundaries with the real queues. [Write progress](../progress/README.md) has a separate proof.

## Reproduce

Use the [pinned tools and private review directory](../tls/README.md#run-from-a-checkout) from a checkout or the unpacked crate.

```bash
python3 -IB verification/limits/verify.py --check-source
python3 -IB verification/limits/verify.py --output "$review/limits"
```

The first command compares the [input hashes](sources.json). Only the second runs the [request](request.json) and requires a `selected_unit_verified` receipt for `limits::fits`.

To check the proof catches an overly permissive gate, let a small output queue excuse an oversized input. Use an independent copy.

```bash
mkdir "$review/over-budget"
cp "$review/limits/"{lib.rs,limits.rs,Spec.lean,Proof.lean,request.json} "$review/over-budget/"
(
  cd "$review/over-budget"
  sed -i 's/\& (output <= output_limit)/| (output <= output_limit)/' limits.rs
  cargo anneal verify --request request.json --receipt-out receipt.json --artifacts artifacts
)
```

Expect a nonzero exit and `proof_failed` during the execution proof at audit time. A setup or compiler error is inconclusive. Keep generated artifacts and receipts private.
