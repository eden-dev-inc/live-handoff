# Follow an upgrade with Eden Logger

Enable `logging` to get [fast-telemetry metrics](telemetry.md) and structured events from the same decisions. One direct dependency is enough. The default and cache-only builds omit both integrations. A metrics-only application can still use `telemetry` without a logger.

For TLS handoff, pass the **logging-enabled** handle to the [local TLS profile](telemetry.md#tls-worker-steps) on each side. Codes `LH100` and `LH101` report a completed or failed step with its duration. For example, `LH101` with `tls_server_await_commit` can accompany a normal source rollback. An `LH101` for `tls_server_reauthorize` after source exit means the replacement cannot serve. Use the supervisor's ownership decision for recovery. A full queue increments the rejection counter and discards that log record without retrying the operation.

A `tls_server_preflight` record describes live control setup. `tls_server_promote_pause` or `tls_server_rollback_pause` reports one completed pause supplied by the host. `tls_server_refused_pause` records successful recovery after a refusal. `LH101` with `tls_server_failed_attempt` records time to failure with no confirmed owner. `tls_server_cleanup` covers deferred work. Outbound steps have the `tls_client_` prefix. Setup failure alone has no pause record. The [host reporting example](telemetry.md#tls-worker-steps) explains the clock and dispatch boundaries.

During [worker interruption](tls.md#interrupted-workers), `LH101` for `tls_server_commit` means a source observed an error after relinquishing ownership. A failed `tls_server_wait_for_exit` means B cannot activate. The same rules apply to `tls_client_` steps. Treat absent records from an interrupted worker as unknown. A log entry cannot authorize a rollback.

## Wire the application

Enable structured events on the dependency in your application's `Cargo.toml`. Add `"shardmap"` to the feature list for a retained cache.

```toml
[dependencies]
live-handoff = { version = "=0.9.0", features = ["logging"] }
```

The host chooses its writer at startup. If it has already configured Eden Logger, keep that configuration. Register a single metric group per runtime. Use the **returned** handle for the rollout, TCP upgrade and reception APIs. An existing controller keeps its original settings.

```rust
use live_handoff::Operation;
use live_handoff::rollout::{Handler, Limits, Outcome, Wave};
use live_handoff::telemetry::{Telemetry, eden_logger, fast_telemetry::Runtime};
use std::time::{Duration, Instant};

eden_logger::init(eden_logger::WriterConfig {
    format: eden_logger::LogFormat::Json,
    ..Default::default() // stderr
});
let runtime = Runtime::new(Default::default());
let (observed, mut logs) = Telemetry::register(&runtime).with_logging(4096);
let rollout = observed.rollout(
    Operation { id: 41, profile: 2 },
    Instant::now() + Duration::from_secs(600),
    Limits {
        window: Duration::from_secs(30),
        min_samples: 100,
        max_error_bps: 50,
        max_latency: Duration::from_millis(100),
    },
)?;
let mut member = rollout.register(None)?;
rollout.advance(&Wave::Connections([member.id()].into()))?;
let request = member.begin()?;
assert_eq!(request.handler(), Handler::Candidate);
// Record the actual application result here.
request.finish(Outcome::Failed);
rollout.rollback()?;
let next = member.begin()?;
assert_eq!(next.handler(), Handler::Source);
next.finish(Outcome::Success);
drop(member);
logs.flush();
# Ok::<(), live_handoff::rollout::Refusal>(())
```

Use a separate handle and queue in each process. The [example host](../examples/common/host.rs) flushes on shutdown for small demonstrations. In production, move `LogDrain` into a host task, call `flush()` periodically and flush once more after all producers finish. Each call takes up to one queue capacity without waiting for new work. It returns the number dequeued. A configured writer or callback can block the draining task. Keep it outside request handling, ownership decisions and application locks.

For an existing structured collector, choose `StructuredSink` at application startup and keep the typed registration alive. In this example the application's receiver can forward records on its own schedule.

```rust
use live_handoff::telemetry::{LogFields, eden_logger};
use std::sync::mpsc::sync_channel;

eden_logger::init(eden_logger::WriterConfig {
    target: eden_logger::LogTarget::StructuredSink,
    ..Default::default()
});
let (send, receive) = sync_channel(512);
let registration = eden_logger::register_sink::<LogFields, _>(move |record| {
    // Count any loss at this second queue in the host's collector.
    let _ = send.try_send(record);
})?;
// Run the service and drain its logs while registration and receive are alive.
# drop(receive);
# drop(registration);
# Ok::<(), &'static str>(())
```

## Bound the cost

- The queue holds a fixed number of small records. Producers use `try_send`. Formatting, writing and sink callbacks happen only in `flush()`. Live Handoff starts no thread and sets no global writer, filter or collector.
- Size capacity for the peak events between drains. At debug level, 256 simultaneous exchanges can generate 512 events for admission and completion alone. Add headroom for registration, removal, controls and errors. An ordinary request does no logging through the plain APIs.
- Monitor `live_handoff_log_rejections_total{reason="full"}` and `{reason="disconnected"}`. A rejected record is lost. Counters and ownership continue independently. Zero capacity rejects every event. Dropping the drain discards queued records. Rejections count failed enqueue attempts only. Track downstream delivery and process exits separately.
- The host filter applies before enqueue and again at emission. Use `EDEN_LOG_LEVEL='info;warn;error'` to omit routine debug traffic. Use `'debug;info;warn;error'` for every level used here, or `'none'` to suppress logs. Filtering leaves metrics intact. Changing the filter cannot restore discarded events.
- Eden Logger timestamps emission. `observed_ns` is monotonic time since that queue was created. `elapsed_ns` is the exact duration sample for a timed event. Never subtract values from two processes. Concurrent producers can finish in different orders. Use the host's process and build metadata to separate A and B.
- This integration uses the published `eden_logger` 0.1.2 sink. It leaves trace extraction features off. If your application enables them independently, drain outside unrelated request spans so the writer cannot attach another request's trace.

## Read the events

All events carry `feature=live_handoff`, `audience=INTERNAL`, a stable `code`, a count and `observed_ns`. Each dimension below uses the same finite values as its metric. The typed sink sees `record.request.dimension` and `record.request.value`. The text and JSON writers use the dimension as the field key. No client, group, operation or socket identifier, payload, address, path, credential or free-form error enters these fields.

| Code | Dimension | Meaning and operator response |
| --- | --- | --- |
| LH100 / LH101 | step | Control completed / failed. Inspect the failing inner step and the enclosing operation. |
| LH110 | selection | Wave accepted. A preview alone never emits this event. |
| LH111 | transition | Phase changed. Check pause, expiry and fencing before issuing another command. |
| LH112 | reason | Admission or control refused. Check the roster and the latest authority. |
| LH113 | health | Candidate eligibility changed. Require a healthy window before expanding. |
| LH114 | reason | A member left, was cancelled or had a forgotten in-flight guard. A forgotten guard fences admission. |
| LH120 | handler | Request pinned to A or B. |
| LH121 / LH122 / LH123 | handler | Success / explicit failure / cancellation. A cancellation contributes to both cancellation and failure counters, with one completion. |
| LH130 / LH131 | shape | A new server or proxy flow was accepted / refused. |
| LH132 | event | Worker parked, could not park, resumed, finished or dropped. A refused park returns its guard. |
| LH133 | outcome | Drained, lost, recycled or handed-off logical connections. Use `count` for batches. |
| LH140 | event | Gate entered drain or park, reached the drain deadline, reopened, or changed ownership status. |
| LH141 | policy | Gate interval finalized. Compare `elapsed_ns` to the source report. |
| LH142 | — | A prepared transfer was abandoned before a commit attempt. Verify restoration before serving. |
| LH143 / LH144 | shape | Successor activated and sent its reply / activated but could not send the reply. Both count as activation. |
| LH150 | shape | Committed cache participant dropped before activation. Keep A fenced and investigate B. |
| LH160 | window | Service CPU sample. `count` is CPU nanoseconds, including zero. `elapsed_ns` is wall time. |

## Inspect a rollback and a missing reply

```sh
export EDEN_LOG_LEVEL='debug;info;warn;error'
cargo run --locked --features logging --example rollout -- fail
cargo run --locked --features logging --example rollout -- cancel
cargo run --locked --features logging --example policies -- recycle
cargo run --locked --features logging,shardmap --example cache -- interrupt
cargo run --locked --features logging,shardmap --example cache -- abandon
```

In the `fail` example, **A runs the controller**. It checks health and pauses the rollout while processing B's error, then records request completion. Here are selected records from A's log in order. The same client stays connected.

| Code | Field | What happened |
| --- | --- | --- |
| LH113 | `health=error_limit` | The candidate exceeded the error budget. |
| LH111 | `transition=error_pause` | A paused expansion. |
| LH122 | `handler=candidate` | The request assigned to B finished with an application error. |
| LH112 | `reason=health` | A refused another advance. |
| LH111 | `transition=rollback` | A routed future work back to the source. |
| LH121 | `handler=source` | A served the next request on that connection. |

In `cancel`, look for the same pause in A's log, then LH114 with `reason=cancelled` and LH123 with `handler=candidate`. The cancelled client disconnects. The remaining client can continue on A after rollback. A request already pinned to B retains its handler through rollback. With concurrent clients, use the controller's status to establish the current phase. Other requests can interleave.

In `recycle`, LH131 marks a late arrival refused by A after the transfer. Count it separately from the two recycled connections in LH133.

For interruption, A reports unconfirmed ownership. B eventually activates and reports LH144 after A exits. For abandonment, B reports LH150 with no activation. In either case keep the source closed. Read [recovery](recovery.md) and reconcile the recorded operation before acting. Logs can be filtered, delayed or lost. They never confer ownership.

Run `bash scripts/verify-package.sh --telemetry` to compare the packaged applications in all three modes. The verifier requires all 21 codes and checks the JSON fields, counts and elapsed sums against the two independent metric exports and the observed client results.

For a canary, compare the controller's `elapsed_ns` to the caller's `canary_ns` fields and the complete client round trip. The controller interval is part of the call. Adding them double counts time. The [TLS benchmark](tls-measurements.md#results) ran with metrics enabled and logging disabled. To measure logging overhead, repeat the same workload with your own sink, filters and queue capacity.

## Managed upgrades

The [management steps](telemetry.md#managed-upgrades) use `LH100` for completed controls and `LH101` for failures. Check `LH111` for phase changes and `LH113` for candidate health. A failed `manage_confirm` must leave the source closed. Inspect the coordinator's owner and repeat the acknowledgement query. Keep this bounded event stream separate from the supervisor's persistent authorization and ownership record.

## Worker groups

An instrumented [worker schedule](groups.md) emits `LH100` for accepted steps and `LH101` for refused operations or invalid plans. Use the [group step labels](telemetry.md#worker-group-scheduling) to distinguish the outcomes. `LH100` with `group_unconfirmed` means the supervisor recorded uncertainty. It does not confirm ownership. No group, socket or operation IDs enter the events.
