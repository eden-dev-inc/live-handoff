# Verify worker admission after an interrupted transfer

A supervisor seals a slot before moving sockets. Only a matching confirmation from the right side of the release boundary can reopen it. The [Rust decision](../../src/supervisor/custody.rs) takes two booleans and an owner report. The controller compares the slot, both generations and profiles, and both process IDs. It obtains each report from that worker's private channel.

| Report for the exact ticket | Before release | After release |
| --- | --- | --- |
| Source resumed | Route to the original | Closed |
| Unconfirmed | Closed | Closed |
| Successor activated | Closed | Route to the replacement |

A mismatched ticket always keeps the route closed. The [specification](Spec.lean) covers all 12 inputs. [Lean](Proof.lean) checks the captured function terminates, leaves caller memory unchanged and returns the required result. Its sequence model shows that no finite sequence of reports after release can restore the source. Updating one modeled slot preserves every other slot.

Run the following on the [pinned toolchain](../README.md#full-replay) from the repository root. Choose a fresh private output directory.

```sh
python3 -IB verification/custody/verify.py --check-source
python3 -IB verification/custody/verify.py --output "$review/custody"
```

The release replay independently changes the decision to accept a stale report, restore the retired source and activate the replacement prematurely. Each must fail the execution proof.

The boolean inputs assume correct ticket comparison, trustworthy reports and a real exit observation. The kernel proof covers the selected decision and its model. The caller pins identify source for review. Check actual descriptor transfer, process behavior and listener isolation with the [two-build exercise](../../docs/supervisor.md#exercise-failures).
