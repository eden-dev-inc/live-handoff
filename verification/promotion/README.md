# Prove the final transfer gates

Closing admission stops new requests so outstanding work can finish. Starting an ownership transfer requires another decision after that drain. It does not itself make the candidate the new owner.

| Operation | Phase | Required observations | Success |
| --- | --- | --- | --- |
| Seal | Rolling | Live authorization, full selection and healthy candidate | Close admission |
| Promote | Sealed | Live authorization, full selection, no in-flight work, healthy candidate and eligible transfer | Wait for confirmation |
| Confirm | Promoting or unconfirmed | Match the exact ID and profile, then apply the authoritative owner report | See [confirmation](../confirmation/README.md) |

The [Rust gate](../../src/rollout/promotion.rs) receives one of three stages and five booleans. [The specification](Spec.lean) gives the required decision, including error precedence. [The proof](Proof.lean) checks all 96 combinations against the compiler capture. Each call terminates with the required action and leaves valid caller memory unchanged. The model shows that a rolling controller cannot jump straight to transfer, draining may start with work outstanding, a busy sealed controller cannot promote and a qualified one can.

[The operation comparison](../identity/README.md) separately checks the exact and newer rules. [The confirmation proof](../confirmation/README.md) checks reply handling and models the resulting state transitions. The [controller](../../src/rollout.rs) holds a lock while it refreshes expiry and health, identifies the stage, passes the observations to the gate and applies the returned action. These call sites are pinned and tested. The compiler capture covers each selected function in isolation.

Full selection means blue/green or a 100 percent canary, including future admissions. A group that happens to include everyone today is insufficient. The host supplies authority and truthful observations. The model assumes a monotonic clock, correct counters, faithful health and selection calculations and serialized state updates. It does not verify task scheduling, the OS, socket transfer or the host's durable decision.

## Reproduce

Use the [pinned tools and private review directory](../tls/README.md#run-from-a-checkout) in a checkout or unpacked archive.

```bash
python3 -IB verification/promotion/verify.py --check-source
python3 -IB verification/promotion/verify.py --output "$review/promotion"
```

Only the second command runs a proof. Check for `selected_unit_verified` and kernel replay for `promotion::decide`. The [request](request.json) selects that function. The [source pins](sources.json) also cover the controller, health calculation and operation comparison.

To test premature promotion, let a busy controller start a transfer in a disposable copy. Keep the proof unchanged and invoke Anneal directly.

```bash
mkdir "$review/premature"
cp "$review/promotion/"{lib.rs,promotion.rs,Spec.lean,Proof.lean,request.json} "$review/premature/"
(
  cd "$review/premature"
  sed -i 's/Stage::Promote if !idle => Action::InFlight/Stage::Promote if !idle => Action::Promote/' promotion.rs
  cargo anneal verify --request request.json --receipt-out receipt.json --artifacts artifacts
)
```

Expect `proof_failed` at the Rust execution lemma. Reject a run that only fails due to source pins, compilation or a missing tool. Keep the receipt and local paths private.
