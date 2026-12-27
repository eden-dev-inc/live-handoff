# Compare the whole operation

A rollout begins with an ID and application profile. Opening a final transfer needs a strictly greater ID for the same profile. After that decision the controller must compare reports with the **new transfer's** ID and profile. A later ID cannot confirm an earlier transfer.

[The Rust comparison](../../src/rollout/identity.rs) accepts four unsigned 64-bit fields and one of two rules. [The specification](Spec.lean) represents each field by its unsigned integer value. [The proof](Proof.lean) compares both compiler paths with the mathematical result over the entire domain. No increment is involved, so the greatest possible ID admits no later operation. Zero and authorization checks for the original operation belong to the host and the constructor.

| Rule | ID check | Profile check |
| --- | --- | --- |
| Newer | Offered ID is greater than the rollout ID | Equal to the rollout profile |
| Exact | Report ID equals the pending transfer ID | Equal to the pending transfer profile |

Anneal selects its scalar MIR profile for this pure comparison. The checker requires that profile, every valid input, termination and the specified return. It also pins the controller and the operation declaration for review. Binding the right fields at the call sites and obtaining an authentic owner report remain outside the verified function. The [controller tests](../../src/rollout/tests.rs) exercise the upper bit of each field, the greatest ID, cancellation and fencing.

## Reproduce

Use [the pinned setup](../tls/README.md#run-from-a-checkout) with an external private `review` directory. Run these commands in a checkout or the unpacked crate.

```bash
python3 -IB verification/identity/verify.py --check-source
python3 -IB verification/identity/verify.py --output "$review/identity"
```

The first command checks [source pins](sources.json). The [request](request.json) selects `identity::decide`. The second command requires kernel replay and a `selected_unit_verified` receipt.

To see why the exact ID matters, change equality to a comparison that would accept a later ID. Run the execution proof directly on the modified copy.

```bash
mkdir "$review/wrong-id"
cp "$review/identity/"{lib.rs,identity.rs,Spec.lean,Proof.lean,request.json} "$review/wrong-id/"
(
  cd "$review/wrong-id"
  sed -i 's/offered_id == expected_id/offered_id >= expected_id/' identity.rs
  cargo anneal verify --request request.json --receipt-out receipt.json --artifacts artifacts
)
```

Expect `proof_failed` for the exact rule in the execution lemma. An error during setup or capture cannot establish this result. Keep receipts private.
