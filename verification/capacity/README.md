# Check concurrent worker admission

[Schedule::start](../../src/groups.rs) calls [capacity::allows](../../src/groups/capacity.rs) before issuing a group. [The specification](Spec.lean) quantifies over every four canonical unsigned 64-bit inputs. It requires success exactly when both the next roster position and the next active count fit their bounds. This includes equality at either limit and the largest representable numbers. The Rust check compares before incrementing.

The [proof](Proof.lean) evaluates the captured comparisons and conjunction symbolically. The caller counts every unresolved transfer against capacity, including an uncertain outcome. The input pins include that caller. The theorem covers the decision under the supplied counts. Runtime [tests](../../tests/groups.rs) exercise bookkeeping, out-of-order completion and stale reports. The [traffic probes](../../docs/groups.md) exercise real worker exits and observations. None of these checks proves the truth of an external supervisor's reports or a scheduling deadline.

From the source or unpacked crate with the [pinned toolchain](../README.md#full-replay) and an empty private review directory, run

```bash
python3 -IB verification/capacity/verify.py --check-source
python3 -IB verification/capacity/verify.py --output "$review/capacity"
```

The source check only checks inputs. The second command requires a verified kernel receipt. The [release checker](../release.py) also changes the active comparison from `<` to `<=` in an isolated copy. Allowing an extra group when capacity is full must fail the original execution proof.
