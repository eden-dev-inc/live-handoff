# Check a pending transfer with Anneal and Lean

If a worker loses the reply to an ownership transfer, reopening the old worker on a late cancellation could give both workers authority. [Rollout::confirm](../../src/rollout.rs) makes this decision while holding the controller lock. [The Rust decision](../../src/rollout/confirmation.rs) takes the operation match, the uncertainty flag and the host's owner report. It returns an action without accessing a socket or store.

## Contract

| Operation | State | Report | Required action |
| --- | --- | --- | --- |
| Different ID or profile | Either pending state | Any | Refuse the operation, leaving the decision unchanged |
| Matches | Promoting | Verified pre-commit cancellation | Return to the source |
| Matches | Unconfirmed | Source | Refuse the late cancellation, keeping admission closed |
| Matches | Either pending state | Unconfirmed | Stay closed and wait for a decision |
| Matches | Either pending state | Successor | Complete promotion |

[Spec.lean](Spec.lean) states the required return and termination for all 12 inputs. [Proof.lean](Proof.lean) checks the captured Rust control flow against that contract and checks that every valid call returns the required decision without changing caller memory. The finite input set comes from two booleans and the three variants of [Owner](../../src/gate.rs). Anneal uses MIR Profile v2 for the returned enum. The proof quantifies over all valid caller memory and all 12 value combinations. The order of both Rust enums matters. Review the mapping when changing a variant.

A second part of the same theorem models the pending operation, fencing and any finite sequence of further reports. An ID or profile mismatch leaves both pending states unchanged. After uncertainty the model can only stay uncertain or reach the active successor for that operation. The latter transition requires the matching successor report. A verified pre-commit cancellation may restore the original worker only before uncertainty.

[The operation proof](../identity/README.md) checks the equality and ordering of the actual unsigned fields. The [promotion proof](../promotion/README.md) checks the earlier gates. The Rust controller supplies the fields from [Operation](../../src/upgrade.rs), reads the phase and applies the action. That dispatch is modeled and tested separately from the captured functions. The [controller tests](../../src/rollout/tests.rs) exercise stale IDs and profiles, repeated replies, late cancellation, successful cancellation and promotion. The host must supply a truthful observation. Verification makes no claim about scheduling, OS behavior, crash recovery, the installed executable or client latency.

## Reproduce the result

Use Linux x86-64 with glibc, Bash, Python 3.12, Cargo, a working bubblewrap sandbox and the [pinned Anneal release](https://github.com/google/anneal/releases/tag/anneal-v0.2.0-alpha.19). Start from the repository root. Use a fresh directory outside the checkout for evidence. The normal library has no Lean or Anneal dependency.

```bash
review=$(mktemp -d)
export XDG_CACHE_HOME="$review/cache"
export PATH="$review/cli/bin:$PATH"
cargo install --locked --root "$review/cli" cargo-anneal@0.2.0-alpha.19
cargo anneal setup
python3 verification/confirmation/verify.py --output "$review/accepted"
cargo test --locked --lib rollout::tests
```

The checker stages the decision file byte for byte and copies the actual owner declaration into a minimal 2024-edition library. The [request](request.json) selects `confirmation::decide`. Look for `selected_unit_verified` in `receipt.json`. Keep the inputs, receipt and artifacts together. The receipt identifies the Rust source hashes, capture, Lean specifications, kernel replay and remaining assumptions. The proof uses the release’s Rust compiler (`f8a08b688`, 1.98.0-nightly) and Lean 4.35.0. The checker validates the compiler commit and digests of the Rust inputs, compiler capture and four Lean modules, including the generated program and expected claim. The public crate continues to support Rust 1.93.0.

Anneal is [experimental](https://github.com/google/anneal/blob/anneal-v0.2.0-alpha.19/docs/alpha.md). Its assurance depends on faithful compiler capture, the restricted Rust semantics, the Lean kernel and foundation, and the integrity of the build environment. Review the specification separately. Keep receipts and generated capture files private because compiler metadata can include absolute host paths. An accepted receipt only applies to its recorded inputs.

## Review a change

CI includes this suite in `python3 -IB verification/release.py --check-source`. The quick check compares the decision, owner and operation declarations, the fencing and confirmation methods, the identity comparison and the proof inputs with [sources.json](sources.json). A matching digest alone provides no proof. On a mismatch, review the change and its effect on the contract, update only the affected SHA-256 entries, then run the full verification and controller tests. Keep the new receipt with the review.

### Check that a late cancellation is caught

Work on an isolated copy of the accepted inputs. This exercise changes no runtime source. The ordinary checker would reject the changed bytes at its source check, so run Anneal directly to exercise the proof itself.

```bash
mkdir "$review/changed"
cp "$review/accepted/"{lib.rs,confirmation.rs,Spec.lean,Proof.lean,request.json} "$review/changed/"
(
  cd "$review/changed"
  sed -i 's/Owner::Source if unconfirmed => Decision::RefuseSource/Owner::Source if unconfirmed => Decision::RollBack/' confirmation.rs
  cargo anneal verify --request request.json --receipt-out receipt.json --artifacts artifacts
)
```

Expect a failed proof for the matching, already unconfirmed source reply. A missing toolchain, compilation error or unrecognized entry point does not demonstrate this property. Keep the failure evidence separate from the accepted receipt.

To test a stale acknowledgement, start another fresh copy of the accepted inputs. Replace `return Decision::WrongOperation;` with `return Decision::Promote;` in `confirmation.rs`. Repeat the direct Anneal command. The execution lemma must fail on a nonmatching operation even if the host reports a successor.
