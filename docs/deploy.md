# Deploy a second build and roll it back

Call the serving build **A** and the candidate **B**. Choose the operation that matches what you want to move.

| Goal | Start here | How to return |
| --- | --- | --- |
| Select a handler for each new request | Follow this guide for the rollout API. A keeps the sockets. | Route future requests back to A. Let admitted requests finish on their selected handler. |
| Accept a signed executable through your management API | The [coordinator](management.md) warms one B process and keeps it through activation. | Roll back before commitment. Once B owns the sockets, use a new deployment. |
| Replace workers behind one listener | The [rolling supervisor](supervisor.md) moves one worker's IPv4 TCP connections together. Other workers keep accepting clients. | Abort before release. After release, resolve ownership and start a fresh worker of the earlier build. |

During a request rollout, A keeps the sockets, decides who handles each request and owns the response and application effects. A can call B through a bounded local channel. Only the final handoff changes the socket owner.

## Rehearse with two real applications

Start in a [clean checkout](../README.md#try-it-locally) on Linux x86-64 with the tools listed there. No privileged socket or running service is required.

```sh
bash scripts/verify-package.sh --canary
```

The canary uses two application builds with one library version. For a library upgrade, [check both directions](versions.md) before relying on a live return.

The script packages the library, unpacks it outside its workspace and builds two applications with different version numbers. Compare [the replies](rollout.md#try-a-canary-and-rollback) and [the timing fields](latency.md) with your run. Request 3 completes on B while request 2 is still on A. Request 5 shows that the fast connection stayed on B. After rollback, requests 6 and 7 both use A. There are two TCP connections for all seven replies.

The arrows follow the demo's completion order. Both TCP clients stay connected to A throughout.

```mermaid
sequenceDiagram
    participant F as Fast client
    participant S as Slow client
    participant A as A (socket owner)
    participant B as B (candidate)
    A->>B: Start and check readiness
    B-->>A: Build 2 ready
    F->>A: Request 1
    A-->>F: Reply from A
    S->>A: Start request 2
    Note over A: Pin request 2 to A
    Note over A,B: Preview and enable 50% canary
    F->>A: Request 3
    A->>B: Dispatch 3
    B-->>A: Result 3
    A-->>F: Reply from B
    S->>A: Finish sending request 2
    A-->>S: Reply from A
    S->>A: Request 4
    A-->>S: Reply from A
    F->>A: Request 5
    A->>B: Dispatch 5
    B-->>A: Result 5
    A-->>F: Reply from B
    Note over A,B: Roll back future requests
    F->>A: Request 6
    A-->>F: Reply from A
    S->>A: Request 7
    A-->>S: Reply from A
```

Run `bash scripts/verify-package.sh` for promotion, group rollback, expiry, connection policies and retained cache tests as well. For a quick source-level rehearsal with one executable playing both roles, run `cargo run --locked --example rollout -- rollback`. Use the two-build script to demonstrate a version change.

To observe a deployment, enable [telemetry](telemetry.md) in each build. Compare the candidate's interval failure fraction and duration distribution with the source, then check the controller's current health before advancing. The same guide explains how to recognize an incomplete transfer and why a missing acknowledgement requires reconciliation.

## 1. Prepare without moving traffic

1. Keep A serving. Verify the exact two builds, application profile, authorization deadline and available resources. Start B, load its configuration, warm resources it can own independently and verify readiness. Do not give both handlers independent write access to a transferred cache.
2. Choose an application boundary, for example the end of one complete reply. Track one exchange per connection. For a long-lived stream, define a resumable checkpoint or let it drain. A timed-out upgrade cannot create a safe checkpoint.
3. Create a [rollout controller](rollout.md#choose-a-wave) with a fresh operation ID, monotonic expiry and explicit limits. Register one `Member` per live connection. Capture baseline error rate, request latency and reply spacing. Agree on a rollback threshold and a separate deadline for unfinished requests.
4. Make A able to serve work after B has answered. Use backwards-compatible data changes during the rollback window. A routing change cannot undo an external write or a schema migration.

## 2. Select the first clients

| Goal | First action | How to expand |
| --- | --- | --- |
| Small canary | Preview `Wave::Canary(5)` and count selected live clients. | After a healthy window and explicit approval, try 25%, then 100%. |
| Blue-green | Preview `Wave::BlueGreen` when every client can use B. | Each client changes on its next exchange. Observe a full healthy window before final transfer. |
| One known connection | Pass verified live IDs to `Wave::Connections`. | Preview again if a client disconnects. A reconnect has a new ID. |
| Strangler Fig by cohort | Select a trusted group with `Wave::Group`. | Add groups in the required order. New members of an enabled group also select B. |

Review `preview`, then call `advance`. Preview cannot authorize the change. Check `assignments()` again as clients arrive and leave. Selection is additive within a rollout. Five percent means five of 100 assignment buckets. A small population can yield zero clients. Use a specific connection for a deterministic first trial.

For each exchange call `begin()` once, invoke the chosen handler once and hold the request guard through response completion. Record the result with `finish`. When the effect of a write is unknown, stop that connection and reconcile it. Do not replay a request on A because B was slow.

## 3. Decide whether to advance

For example, with a 60-second window, 100 required B results, `max_error_bps = 100` and `max_latency = 250 ms`, 99 completions are too few. Two failures out of 100 exceed 1%. One completed request at 251 ms exceeds the maximum, even if the p99 looks healthy. These are illustrative limits. Choose values from your service objectives.

Read `status().phase` and `status().health` together. Check B counts in `previous` and `current`, unfinished work in `in_flight` and [client-side latency](latency.md#measure-your-own-service). Each advance starts a new window. A healthy result allows an operator to expand. It never enables a larger wave by itself.

* **Pause** with `pause()` to hold the current assignments. Clients already using B can continue using it. Existing A clients stay on A and new clients start there. Wait for a healthy window and explicitly advance to resume.
* **Roll back** when B should receive no new work. Verify A can still serve, abort any staged resources and call `rollback()` before promotion. Let outstanding B work finish exactly once. Confirm the next requests use A and stop B only after resolving its work.
* **Fence** with `fence()` if the host can no longer establish authority. Close admission and reconcile the external decision. Expiry is checked on controller activity. Schedule cleanup independently of traffic.

## 4. Verify rollback with a request still running

This executable example isolates the selection rule. The [two-process demo](../examples/rollout.rs) shows how the host calls B and checks actual replies.

```rust
use live_handoff::Operation;
use live_handoff::rollout::{Handler, Limits, Outcome, Phase, Rollout, Wave};
use std::time::{Duration, Instant};

let limits = Limits {
    window: Duration::from_secs(60),
    min_samples: 100,
    max_error_bps: 100,
    max_latency: Duration::from_millis(250),
};
let rollout = Rollout::new(
    Operation { id: 41, profile: 1 },
    Instant::now() + Duration::from_secs(3600),
    limits,
)?;
let mut chosen = rollout.register(None)?;
let mut peer = rollout.register(None)?;
let wave = Wave::Connections([chosen.id()].into());
let preview = rollout.preview(&wave)?;
assert_eq!(preview.iter().filter(|a| a.next == Some(Handler::Candidate)).count(), 1);
rollout.advance(&wave)?;

let held = chosen.begin()?;
assert_eq!(held.handler(), Handler::Candidate);
rollout.rollback()?;
assert_eq!(rollout.status().phase, Phase::RolledBack);
assert_eq!(rollout.status().in_flight, 1);

let other = peer.begin()?;
assert_eq!(other.handler(), Handler::Source);
other.finish(Outcome::Success);
assert_eq!(held.handler(), Handler::Candidate);
held.finish(Outcome::Success);

let next = chosen.begin()?;
assert_eq!(next.handler(), Handler::Source);
next.finish(Outcome::Success);
let status = rollout.status();
assert_eq!((status.candidate.completed, status.source.completed, status.in_flight), (1, 2, 0));
# Ok::<(), live_handoff::rollout::Refusal>(())
```

A completed rollback ends that rollout. Start another with a fresh operation ID and re-register the live connections if you want to try B again.

## 5. Transfer ownership or recover

Selecting B for every request still leaves A responsible for the service. The [promotion example](rollout.md#promote-once) uses one remaining TCP flow. The public handoff supports one server flow or one proxy pair per transfer. For a tracked set, choose [drain or recycle](policies.md). Do not assume a 100% rollout can transfer an arbitrary socket collection at once.

| Last verified observation | Safe action |
| --- | --- |
| Healthy full wave, including future clients | Call `seal()`. Stop new work, let every request finish and stage the [transport](recovery.md) and any [cache](cache.md) with one fresh handoff ID. |
| Staging failed or the sealed window expired | Cancel staging and recover A's resources. Roll back only when A is eligible and ownership is certain. |
| All participants ready | Recheck with `promote(handoff)` immediately before commit. If it refuses, abort staging and inspect the reason. |
| Promotion began, proven cancellation before commit | Only after confirming every resource is on A, use `confirm(handoff, Owner::Source)`. |
| Commit reply missing or only some participants confirmed | Report `Owner::Unconfirmed` for that handoff, close both local paths and reconcile with B. Do not restart A on the old handles. |
| B owns every participant | Confirm `Owner::Successor`. Verify service and retire A. Returning to an earlier build now requires a new compatible deployment or cold recovery. |

A paused wave, routing rollback and a failed ownership transfer require different actions. Keep the operation ID, generation and decision in the host's recovery record. Follow the [failure guide](recovery.md) before restarting after a crash.
