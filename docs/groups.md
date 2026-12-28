# Move worker groups independently

A TLS replacement can serve only after its source process exits. A single busy connection can therefore delay promotion for that entire process. Give groups separate workers if they should be able to finish independently. Keep serving in each original worker while its own setup completes.

Use [request routing](rollout.md) for a reversible canary. Use `groups::Schedule` for the later step of moving independently owned resources. A group here is one set of workers that share an exit requirement. It need not correspond to a canary cohort. Never split one source process or one exclusive resource across separate entries.

## Drive the supervisor

The host supplies a roster of trusted operations in the desired start order. Choose a positive limit. Use fresh, strictly increasing nonzero IDs and nonzero compatibility profiles. Record each operation against the actual workers outside the scheduler. A group ID cannot replace the separate grants, timeouts, admission checks or endpoint ownership rules in the [TLS supervisor contract](tls.md#supervisor-contract).

```rust
use live_handoff::{Operation, groups::{Event, Schedule}};

fn example() -> Result<(), live_handoff::groups::Error> {
    let roster = (101..=103).map(|id| Operation { id, profile: 5 });
    let mut plan = Schedule::new(roster, 2)?;
    let slow = plan.start().expect("worker 1");
    let fast = plan.start().expect("worker 2");
    assert!(plan.start().is_none());

    // The host must record this before allowing any member to commit.
    plan.record(fast, Event::BeginCommit)?;
    // The host has now verified exclusive activation of the whole group.
    plan.record(fast, Event::Activated)?;
    let next = plan.start().expect("worker 3");
    assert_eq!(next.id, 103);

    // The first worker received no commit permission and has resumed.
    plan.record(slow, Event::Restored)?;
    assert_eq!(plan.active(), 1);
    Ok(())
}
# example().expect("valid sequence");
```

Keep the plan in one supervisor event loop. Call `start()` until it returns `None`, dispatching each operation to its own worker without waiting inside the loop. Process verified reports as they arrive and refill capacity after each terminal result. A return of `None` can mean every slot is busy. Use `is_finished()` to check that every operation reached a terminal state and `phase(operation)` to inspect its outcome.

| Observation or action | Record | What happens to the slot |
| --- | --- | --- |
| The host is about to permit any member to commit | `BeginCommit` | Retained. Record this before issuing a grant if the grant permits commit. |
| Every source resumed before any commit permission | `Restored` | Released. No other group changes. |
| Commit may have happened and a report is missing | `Unconfirmed` | Retained. Fence ambiguous paths and reconcile. |
| All required source exits and successor activations are verified | `Activated` | Released. A late rollback is refused. |
| Every participant was fenced and verified stopped | `Stopped` | Released. Recover cold with fresh connections. |

The supervisor must verify each report and apply the [recovery rules](recovery.md). Partial activation or a deadline alone cannot settle a transfer. After commit permission, a source report cannot reopen that group. If the supervisor dies, reconcile externally. A new in-memory plan cannot establish custody. Returning to an earlier build after successful activation takes a new deployment.

## Exercise independent workers

Run from a clean checkout with the [test prerequisites](../CONTRIBUTING.md). The packaged Rust scheduler admits the transfers. The local traffic driver verifies both TLS roles with synthetic fixed-size exchanges.

```bash
bash scripts/verify-package.sh --tls-latency --connections 12 --group-size 4 \
  --max-active 2 --trials 1 --check-groups
```

In `held`, the first worker reads a request and signals a barrier. A second group then promotes and answers twice on each original socket. That frees a slot for a third group to do the same while the first request stays open. The supervisor then releases the first request and checks its original reply and the later promotion. In `held-rollback`, the first group instead resumes on the source while the other groups stay on their successors. Check `peak_active`, `groups_promoted_during_hold` and `held_group_owner`. The driver checks the build and sequence of every reply and closes the listener before the trial. A missing report, wrong build or duplicate reply fails the check. The synchronization deadline bounds the test. It sets no latency target.

For timings, compare identical connection counts and group sizes with `--max-active 1` (the default) and `--max-active 2`. Omit `--check-groups` for the serial run. Compare [per-socket pauses, client RTT and rollout windows](tls-measurements.md#interpret-the-samples). More parallelism can increase contention and tail latency. Do not sum overlapping group durations.

## Size the deployment

The plan stores one record per group. The concurrency limit covers in-progress transfers, including unconfirmed ones. It does not bound enrolled connections, ordinary serving workers or the memory used by application state. In the timing example all worker pairs start before measurement. For 256 sockets at 16 per worker, allow for 16 pairs, a scheduler process, the driver and launch tools. Each active pair adds up to 16 receiver threads and four transfer lanes, plus a delayed request thread during a probe. Budget descriptors, stacks, TLS buffers and process limits on both builds. Measure the actual resident memory on the deployment host. Keep the limit at one when overlapping groups would exceed any budget.

Use [`Telemetry::schedule`](telemetry.md) for control durations and failures. The [admission proof](../verification/capacity/README.md) checks the queue and concurrency predicate with the counts supplied by the controller.
