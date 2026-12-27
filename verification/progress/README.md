# Check pending TLS output

Before staging a connection, both workers must agree about the bytes waiting for the socket. An update advances the write generation. Output already written in that new generation makes a trailing update ambiguous. The workers track provenance explicitly and never infer it from encrypted bytes.

| Tracked output | Required queue length | Write position in the current generation |
| --- | --- | --- |
| Application | Empty, or any length with a positive position | Zero is valid only for an empty queue |
| Update request | At least one byte, possibly just an unsent suffix | Zero |
| Deferred update reply | At least the complete reply, 27 bytes in this profile | Zero |
| Unsupported or mixed | Always refuse | Always refuse |

[The Rust decision](../../rustls/src/handoff/buffers/progress.rs) checks these conditions when the profile enables pending updates. The [state codec](../../rustls/src/handoff/state.rs) checks the original and the staged copy. Independent [byte limits](../limits/README.md), a valid protocol boundary, matching authorization and the [worker ownership checks](../tls/README.md) still apply.

## What Lean checks

[The specification](Spec.lean) covers four output kinds and every unsigned 64-bit queue length, write position and update size. [The proof](Proof.lean) ties those comparisons to the compiled decision and checks termination and the exact result. The caller supplies the real update size, the current position and a truthful output classification. The proof does not establish those observations, the TLS key schedule, wire integrity or the supervisor's actions.

Run `bash scripts/verify-package.sh --tls` on a clean checkout to exercise both roles from the archive. The [short-write test](../../rustls/src/server/handoff/test.rs) sends the first 13 bytes of an update behind application output. A 13-byte cap refuses the 14-byte remainder. A 14-byte cap stages it. Dropping that stage leaves the original worker able to finish the update and send its next reply. The [client tests](../../rustls/src/client/handoff/test.rs) check retained progress, per-connection limits, cleanup and continued service after refusal.

## Reproduce

Follow the [pinned setup](../tls/README.md#run-from-a-checkout) and create a private review directory outside the checkout or unpacked crate.

```bash
python3 -IB verification/progress/verify.py --check-source
python3 -IB verification/progress/verify.py --output "$review/progress"
```

The source check compares [pins](sources.json). The [request](request.json) must produce a `selected_unit_verified` receipt for `progress::valid` with kernel replay.

Try requiring only one of the two conditions for a reply. Work on a disposable copy.

```bash
mkdir "$review/ambiguous-reply"
cp "$review/progress/"{lib.rs,progress.rs,Spec.lean,Proof.lean,request.json} "$review/ambiguous-reply/"
(
  cd "$review/ambiguous-reply"
  sed -i 's/(pending >= update_size) \& (write == 0)/(pending >= update_size) | (write == 0)/' progress.rs
  cargo anneal verify --request request.json --receipt-out receipt.json --artifacts artifacts
)
```

Require a nonzero exit and `proof_failed` at the reply branch of the execution proof. An earlier setup or capture failure is inconclusive. Keep generated receipts private.
