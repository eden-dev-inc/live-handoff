# Check deployment freshness

[Coordinator::upload](../../src/management.rs) checks the operation ID against the supervisor's last reserved ID and the candidate release against the serving release. [The Rust decision](../../src/management/admission.rs) takes four unsigned 64-bit values. Both comparisons must pass. Equality on either side refuses the attempt, even at the largest representable value.

The [specification](Spec.lean) requires an increase of at least one in both mathematical values. The [proof](Proof.lean) evaluates the captured comparisons and their conjunction for every canonical input. It uses the same unsigned-word reasoning as the [capacity proof](../capacity/README.md). The release verifier changes each comparison to an inclusive one in separate copies. Both copies must fail the original proof.

Run the following commands with the [pinned toolchain](../README.md#full-replay) and a private output directory.

```sh
python3 -IB verification/admission/verify.py --check-source
python3 -IB verification/admission/verify.py --output "$review/admission"
```

The first command checks the input pins, including the caller. The second requires a kernel receipt. This theorem assumes accurate inputs. Reserved ID storage across restarts, availability of the second ID, host authorization, signature verification, filesystem integrity and actual process behavior require independent checks. See the [admission tests](../../tests/management.rs) and [two-build exercise](../../docs/management.md#run-two-builds).
