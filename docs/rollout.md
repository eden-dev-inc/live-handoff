# Switch handlers at request boundaries

Use `live_handoff::rollout` when the original server can keep its sockets and run either of two compatible handlers. The server (A) admits each exchange, chooses a handler once and owns the response, storage changes and audit result. The candidate (B) handles only the selected work. An ordinary TCP or cache upgrade never creates this controller.

See the [deployment runbook](deploy.md) for a trace of the two clients, the rollback procedure and a tested example with an outstanding request. Read [the latency guide](latency.md) to separate routing decisions from customer-visible delays.

## Try a canary and rollback

Run `bash scripts/verify-package.sh --canary` from a clean checkout. Build 1 adds one to the request ID. Build 2 adds two. On two established connections, the controller previews `Wave::Canary(50)` before enabling it. One client uses build 2 twice while the other stays on build 1. A rollback returns the next request on each connection to build 1. The verifier checks the seven replies in completion order. The following transcript is the application’s standard output. Timing measurements go to standard error.

```text
prepared A=1 B=2
request=1 handler=Source build=1 result=2
request=3 handler=Candidate build=2 result=5
request=2 handler=Source build=1 result=3
request=4 handler=Source build=1 result=5
request=5 handler=Candidate build=2 result=7
request=6 handler=Source build=1 result=7
request=7 handler=Source build=1 result=8
phase=RolledBack requests=7
```

Request 3 finishes while request 2 is still waiting for its delimiter. Neither a new assignment nor rollback changes the handler of a request already in progress.

## Promote the replacement

Run the full `bash scripts/verify-package.sh` check to exercise promotion, explicit rollback and expiry as well. Both applications build the [packaged rollout example](../examples/rollout.rs) with just `live-handoff` declared. The promotion run selects both clients at their next request boundary.

Run `cargo run --locked --features logging --example rollout -- fail` to try an explicit application failure. B returns error code 255 for request 7. The controller pauses and refuses expansion. After rollback the same TCP client sends request 5 to A. The five requests produced five replies and one failure. No request was retried.

The `cancel` case closes one client before its request delimiter arrives. A's controller records one failed exchange against the assigned candidate, even though the incomplete request never reaches B. The controller pauses and refuses the next advance. The other connection receives a reply from A after rollback. Compare the four replies with five recorded requests using the [telemetry guide](telemetry.md).

| Request | Client | Build in the promotion run | What happens |
| --- | --- | --- | --- |
| 1 | Fast | 1 | The source serves normally. |
| 2 | Slow | 1 | The client sends a prefix and withholds the delimiter. |
| 3 | Fast | 2 | A asks its approved child to compute one response. Request 2 is still open. |
| 4 | Slow | 2 | Request 2 first finishes on build 1. The same client sends its next request on the same socket. |
| 5 | Fast | 2 | The operator resumes after a healthy window. Rollback and expiry runs instead use build 1 here. |
| 6 | Fast | 2 | After exclusive promotion, B answers directly on the original socket. |

The example runs two processes during rollout. Its small private pipe exchange is synchronous for clarity. Use bounded, independently scheduled dispatch in a concurrent host. For final transfer the example stops the temporary handler child and launches the same approved executable through `Upgrade`. Only that final process receives the remaining server flow. The original controller stays alive to observe the result.

## What stays fixed during a wave

A request keeps the handler chosen when it began. Even if a health event pauses the rollout or an operator rolls back, the current request must finish on that handler. An assignment preview describes a future boundary and never starts work. After sealing, no member can begin, even one that was idle. The [routing proof](../verification/routing/README.md) covers the admission rule and arbitrary changes to the other members. The host still has to respect the returned handler and avoid retrying uncertain effects.

## Choose a wave

The host verifies the build pair and supplies a new increasing operation ID and shared application profile. Convert the separate rollout authorization to a monotonic expiry without extending it. Check any earlier revocation on admission. Use one controller per authorized pair and keep one `Member` for the whole life of each connection.

```rust
use live_handoff::Operation;
use live_handoff::rollout::{Group, Handler, Limits, Outcome, Rollout, Wave};
use std::time::{Duration, Instant};

let limits = Limits {
    window: Duration::from_secs(60),
    min_samples: 100,
    max_error_bps: 100,
    max_latency: Duration::from_millis(250),
};
let op = Operation { id: 41, profile: 1 };
let rollout = Rollout::new(op, Instant::now() + Duration::from_secs(3600), limits)?;
let mut client = rollout.register(Some(Group(7)))?;
let wave = Wave::Connections([client.id()].into());
let preview = rollout.preview(&wave)?;
assert_eq!(preview[0].next, Some(Handler::Candidate));
rollout.advance(&wave)?;

let request = client.begin()?;
let response = match request.handler() {
    Handler::Source => 10 + 1,     // Call your original handler here.
    Handler::Candidate => 10 + 2,  // Call the approved replacement here.
};
assert_eq!(response, 12);
request.finish(Outcome::Success);
# Ok::<(), live_handoff::rollout::Refusal>(())
```

| Approach | Use when | Pass to `preview` and `advance` |
| --- | --- | --- |
| Blue-green | B is ready for every connection at its next boundary. | `Wave::BlueGreen` |
| Canary | Start small and raise the percentage after observing real results. | `Wave::Canary(5)`, then `Wave::Canary(25)` |
| Strangler Fig by connection | Move a known connection or set without following reconnects. | `Wave::Connections([first.id(), second.id()].into())` |
| Strangler Fig by group | Migrate a verified cohort including future arrivals. | `Wave::Group(Group(7))` |

Select live IDs from `assignments()`. Display the opaque ID to an authorized operator. Resolve that ID against the same operation when applying a command. If one named connection disappeared the entire selection fails. IDs contain no addresses or user data. Allocate groups from trusted local identity or service policy. Never let an inbound header, connection ID or group number establish authority. Register a new member if identity changes.

Each advance adds to the existing selection. A canary covers the indicated number of buckets out of 100. The operation ID offsets a fixed permutation of consecutive registrations. This makes selection repeatable, including new arrivals. A small live population or uneven request rates can give a different traffic share. The assignment is predictable and unsuitable as an access check. Reducing a percentage requires rollback and a new rollout.

## Own the exchange

1. Let A finish the previous exchange. Call `begin()` exactly once before selecting the next handler. Retain the guard across reads, computation, effects, writes and accounting. A stalled request holds no controller lock. Process only one exchange at a time on each connection.
2. Invoke only the selected build. Supply a trusted executable, bounded request and response protocol, timeouts, peer validation and resource limits. Keep external effects with one owner. The library does not launch B, parse your protocol or authorize requests during coexistence.
3. Record the final outcome with `finish`. Use `Outcome::Failed` for a known failure. If the result is ambiguous, close that connection, abandon the guard and reconcile effects using the application's records. Dropping the guard records one failure and removes the member. Never resend uncertain work to A.
4. Drop the member on disconnect. For an in-process rollout, rebuild local state explicitly. The controller, its counters, handler references and ordinary heap allocations disappear on process exit. Review [memory limits](memory.md) and [cache ownership](cache.md) before retaining any logical state.

## Control expansion and failure

The first wave needs explicit operator approval. Each later advance and final promotion requires healthy candidate observations. `status()` reports the phase, wave number, live and in-flight counts, per-build results, cumulative and worst latency and the two most recent candidate windows. `assignments()` reports the current and next handler. An in-flight exchange whose next handler differs is pending.

* A full window starts at advance. Count B exchanges from this wave in the window where they finish. Older requests still contribute to lifetime totals. The last complete window must meet the minimum sample count. A failure fraction or maximum duration above the configured limit in either that window or the current partial window blocks expansion. A basis point equals 0.01%. Host deadlines must bound unfinished requests.
* Missing observations or a breach pause expansion. `pause()` also freezes assignments explicitly. Existing B clients can keep producing evidence. Pending first switches wait and new clients start on A. A healthy window alone never resumes traffic. Advance explicitly, even to resume the same selection. If no B client remains to provide evidence, roll back.
* `rollback()` and expiry stop new B assignments. Pinned exchanges finish once on their original build. Only an independently authorized A can serve future work. Call `fence()` immediately if admission is uncertain. The host must stop and reap unused workers.
* There is no timer thread. The controller checks time on admission, observation and transitions. Schedule host cleanup at expiry even on a quiet service. Never rely on an old preview or cached status for authorization.

## Promote once

Advance to blue-green or 100% and collect fresh healthy observations. Stop new work with `seal()`. Let all pinned requests finish. If staging expires, keep admission closed until the host aborts staging and confirms A can resume. Obtain a new, separately approved handoff ID and use the same application profile.

Prepare the [transport and optional cache](recovery.md) under the host's ownership protocol. Call `promote(handoff)` immediately before the commit. This rechecks expiry, observation freshness, compatibility and outstanding requests. Leave enough observation time for staging. If a check fails, abort the staged transfer before calling `rollback()`.

After `promote`, neither a timer nor a rollback can select A. Call `confirm(handoff, owner)` with the outcome of that exact external operation.

| Verified observation | Action |
| --- | --- |
| Proven pre-commit cancellation and A owns all resources | Confirm `Owner::Source`. Future work may return to eligible A. |
| Missing decision reply or activation still uncertain | Confirm `Owner::Unconfirmed` and keep both local paths closed. Only a matching successor confirmation can finish. |
| B acknowledged exclusive ownership of every required participant | Confirm `Owner::Successor`, remove temporary dispatch and retire A. |

A report with a different operation ID or profile returns `Refusal::Operation` while transfer is pending, even after an uncertain outcome. A repeat of `Owner::Unconfirmed` leaves both local paths closed. A late `Owner::Source` cannot reopen A. After promotion, further confirmations return `Refusal::Phase`.

Check the actual report's operation, active owner, unresolved work, participating stores and restart policy. A handler response is never ownership proof. This in-memory controller neither replaces the host's restart safeguards nor recovers a crashed process.

### What the confirmation proof checks

The [promotion guide](../verification/promotion/README.md) covers 96 gate inputs, including the second deadline and health check after draining. [The identity guide](../verification/identity/README.md) explains when an operation must be newer and when it must match exactly. The [verification guide](https://github.com/eden-dev-inc/live-handoff/blob/main/verification/confirmation/README.md) includes the contract, proof and a failing example. It uses Anneal and Lean to check the Rust function that selects a decision for a pending transfer. The 12 inputs combine whether the operation matches, whether the outcome is already uncertain, and one of the three owner reports. The controller compares the operation ID and profile, serializes access and applies the decision. The proof models repeated reports and fences. The Rust controller tests exercise dispatch and state updates, including operations that differ only in the high bits.

The host must authenticate the report and establish exclusive ownership before confirming a successor. The proof assumes truthful inputs. Operating-system behavior, application effects, crash recovery and timing are outside its scope. Anneal is experimental. No verification tool is needed to build or run the service.
