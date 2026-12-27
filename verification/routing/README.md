# Keep one handler for the lifetime of a request

A request is still waiting for its delimiter on the first connection. The operator selects a second connection for the new build. That client can start and finish work on the candidate. Run `bash scripts/verify-package.sh --canary` in a clean checkout to see the overlap on two TCP connections. In this demo the slow request finishes before rollback. The [rollout guide](../../docs/rollout.md#try-a-canary-and-rollback) shows the replies in order.

The [controller test](../../src/rollout/tests.rs) `busy_connections_keep_their_handler_across_shared_changes` holds the slow request open across a health pause and rollback. It checks that both active requests keep their handlers while the next idle admission returns to the source.

## What is checked

[The Rust decision](../../src/rollout/routing.rs) reads the rollout mode, a busy bit and three selection predicates. Anneal captures the compiler's control flow for this exact function. [The proof](Proof.lean) covers all 64 inputs and all valid caller memories. Every call must return the specified action without changing caller memory.

| State at admission | Decision |
| --- | --- |
| Already busy, in any mode | Refuse a second request |
| Sealed or otherwise closed | Refuse admission |
| Before a wave, after expiry during rollout, or after rollback | Use the source |
| Paused manually or by shared health | Keep this member's current handler |
| Rolling and selected by ID, percentage bucket or group | Use the candidate |
| Rolling and unselected | Use the source |

Blue/green selects every bucket. A canary selects buckets below its percentage. Group and direct selection add members to the same wave. A sealed rollout that expires remains closed. A preview asks about the next idle boundary, even when the connection has an active request.

[The model](Spec.lean) treats the member map as a function on arbitrary connection IDs. It follows any one busy request up to its own completion or removal. Other members may start, finish, leave or join. Global policy may change in any order, even more often than the controller allows. Admission always uses the same specified action as the Rust check. Induction over this history preserves the watched member's handler and busy bit. A concrete history shows distinct active handlers on two connections during a shared health pause and rollback.

## What the host supplies

The [controller](../../src/rollout.rs) refreshes expiry and health, validates the wave, reads sets and compares buckets under a lock. It writes the selected handler into the member and the request on successful admission. The proof assumes these observations and updates are faithful. It does not establish the clock, set operations, mutex, Rust lifetimes, recovery from a crashed process, response ordering or application effects. The host must retain the request, dispatch to its chosen handler once and resolve the final outcome. [Controller tests](../../src/rollout/tests.rs) cover mixed selection, sealed admission, cancellation and 4,096 members.

## Replay

Use [the pinned tools and sandbox](../tls/README.md#run-from-a-checkout) and a fresh `review` directory outside the repository. Run from a checkout or the root of the unpacked crate.

```bash
python3 -IB verification/routing/verify.py --check-source
python3 -IB verification/routing/verify.py --output "$review/routing"
```

The first command only compares [source pins](sources.json). The second requires a kernel-checked `selected_unit_verified` receipt for `routing::decide`. The [request](request.json) compiles the decision unchanged in a minimal Rust 2024 crate. Keep the receipt and artifacts private. No verification tool runs in the service.

To check that a second request cannot switch handlers, change just the busy result in a disposable copy. Bypass the source digest check for this copy so that the Rust execution proof has to reject the change.

```bash
mkdir "$review/busy"
cp "$review/routing/"{lib.rs,routing.rs,Spec.lean,Proof.lean,request.json} "$review/busy/"
(
  cd "$review/busy"
  sed -i 's/return Action::Busy;/return Action::Candidate;/' routing.rs
  cargo anneal verify --request request.json --receipt-out receipt.json --artifacts artifacts
)
```

Expect `proof_failed` in the execution lemma for an already busy member. A setup error or a pin mismatch is inconclusive.
