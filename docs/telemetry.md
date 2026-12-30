# Observe a deployment with fast-telemetry

Use the `telemetry` feature to answer three questions. Which handler finished each request? Why did the rollout pause? Did the successor activate and did the source receive its reply?

The application owns registration, collection and export. Enable [logging](logging.md) to add a bounded queue of structured Eden Logger records to the same events. Live Handoff starts no telemetry thread, opens no metrics listener and sends no data to a collector. The default and `shardmap`-only builds omit fast-telemetry. Enabling the feature leaves plain constructors silent.

## Connect a host

Enable metrics on the dependency in your application's `Cargo.toml`. Include `"shardmap"` in the feature list if the service also transfers a retained cache.

```toml
[dependencies]
live-handoff = { version = "=0.9.0", features = ["telemetry"] }
```

Register **once per runtime**, then share the handle or clone it. Repeated registration creates duplicate series. Use the re-exported fast-telemetry 0.11.0 API or pass a matching runtime the application already owns.

The snippet below calls the instrumented API directly. If you copy an example that uses `#[cfg(feature = "telemetry")]`, also declare the feature in your own application's `[features]` table as `telemetry = ["live-handoff/telemetry"]`. Run the application with `--features telemetry`. Cargo evaluates that condition in the application crate. The [cache walkthrough](cache.md) shows the complete manifest.

```rust
use live_handoff::Operation;
use live_handoff::rollout::{Handler, Limits, Outcome, Wave};
use live_handoff::telemetry::{Telemetry, fast_telemetry::Runtime};
use std::time::{Duration, Instant};

let runtime = Runtime::new(Default::default());
let metrics = Telemetry::register(&runtime);
let rollout = metrics.rollout(
    Operation { id: 41, profile: 2 },
    Instant::now() + Duration::from_secs(600),
    Limits {
        window: Duration::from_secs(30),
        min_samples: 100,
        max_error_bps: 50,
        max_latency: Duration::from_millis(100),
    },
)?;
let mut client = rollout.register(None)?;
rollout.advance(&Wave::Connections([client.id()].into()))?;

let request = client.begin()?;
assert_eq!(request.handler(), Handler::Candidate);
// Dispatch to B here. Finish once, after the service knows the result.
request.finish(Outcome::Success);
rollout.rollback()?;
let next = client.begin()?;
assert_eq!(next.handler(), Handler::Source);
next.finish(Outcome::Success);

// Run this part in the application's scrape handler.
let mut text = String::new();
metrics.export_prometheus(&mut text);
assert!(text.contains("live_handoff_requests_total{handler=\"candidate\"} 1\n"));
assert!(text.contains("live_handoff_transitions_total{transition=\"rollback\"} 1\n"));
# Ok::<(), live_handoff::rollout::Refusal>(())
```

For a structured collector, pass a `MetricVisitor` to `runtime.visit_metrics_for_scope(&SCOPE.into(), &mut visitor)`. Import `SCOPE` from `live_handoff::telemetry`. The [collector test](../tests/telemetry.rs) compares the runtime's counters and histogram totals with the text export.

| Stage | Entry point with the same arguments as the ordinary API |
| --- | --- |
| A selects handlers | `metrics.rollout(...)` replaces `Rollout::new(...)` |
| Either process captures or restores progress | `metrics.checkpoint(...)`, `metrics.take_unread(&mut progress)` and `metrics.flush_pending(&mut endpoint)` wrap the corresponding progress and endpoint methods |
| A stages or tracks sockets | `metrics.upgrade(policy)` replaces `Upgrade::new(policy)` |
| B takes a server, a proxy pair or a listener | `metrics.receive(...)` replaces `Activation::receive(...)` |
| B takes TCP and a retained cache | `metrics.receive_cached(...)` replaces `cache::Pending::receive(...)`. Call `pending.activate()` only after the application is ready |

Create a fresh runtime in B. Counters reset on process exit. Preserve the host's instance and build identity in the collector so that a final A scrape and an initial B scrape stay distinguishable. The fixed scope is `live_handoff`. Every handle clone aggregates into the same series, across deployments. There are no client, group or operation IDs, error strings, socket addresses, credential values, percentages or request contents in those labels.

## TLS worker steps

For [TLS handoff](tls.md#enable-tls), enable `tls` and `telemetry` together, or `tls` and `logging` for both metrics and structured records. Attach the handle to the local profile in **each** worker, before creating the original endpoint or calling `receive`. The example below accepts an existing server profile. Use the same builder on a client profile.

```rust
#[cfg(feature = "tls")]
fn observe(
    profile: live_handoff::tls::server::Profile,
    metrics: &live_handoff::telemetry::Telemetry,
) -> live_handoff::tls::server::Profile {
    profile.with_observer(std::sync::Arc::new(metrics.clone()))
}
```

The control duration histogram and error counter reuse the existing `step` label. Prefix the step below with `tls_server_` on an inbound profile and `tls_client_` on an outbound profile. Each attempted step contributes one duration in nanoseconds, even on failure. Skipped steps contribute no observation. Normal TLS reads and writes do not call this observer.

| Worker | Step | Interval |
| --- | --- | --- |
| Source | `preflight` | Authenticate B and bind the grant during live service on the split path. |
| Source | `prepare` | Check eligibility, offer current state and wait for readiness. The one-call path includes control authentication here. |
| Source | `rollback` | Close the prepared channel and recover the original endpoint. |
| Source | `commit` | Release the original and attempt the commit signal. An error is irreversible. |
| Successor | `accept` | Authenticate A on the dedicated control channel. This is part of `stage`. |
| Successor | `stage` | Check the initial grant, establish control, wait for the offer, restore state and verify initial authorization. A may still serve during this interval. |
| Successor | `await_commit` | Report readiness and wait for commit. A pre-commit rollback closes this channel. |
| Successor | `wait_for_exit` | Wait for the original process to exit. |
| Successor | `reauthorize` | Recheck the socket, grant and current authorization. |
| Successor | `activate` | Install pending state. The application still has to resume I/O. |
| Supervisor | `promote_pause` | From stopping A on this socket until B can serve, including source exit, reauthorization, installation, flushing and dispatch. |
| Supervisor | `rollback_pause` | From stopping A until the rolled-back endpoint is back in service on A. |
| Supervisor | `refused_pause` | From stopping A until A can serve after a refusal. The failed `prepare` remains visible. |
| Supervisor | `failed_attempt` | Time from parking to a terminal failure or uncertain outcome. This increments the error counter. There is no completed pause sample. |
| Supervisor | `cleanup` | One deferred cleanup operation, such as reaping a retired process after service resumes. Work required for service stays inside the pause. |

The host sees the dispatch boundary. Report the outcome **once per parked connection** with `record_tls_outcome`. Use one supervisor clock or two readings of the same host's `CLOCK_MONOTONIC` within one time namespace. A preflight failure leaves A running and has no pause sample. If service never resumes, use `TlsOutcome::Failed` and monitor recovery separately. Report shared cleanup once, even for a group of sockets.

```rust
#[cfg(feature = "tls")]
fn record(
    metrics: &live_handoff::telemetry::Telemetry,
    outcome: live_handoff::telemetry::TlsOutcome,
    parked: std::time::Instant,
    observed: std::time::Instant,
) {
    if let Some(elapsed) = observed.checked_duration_since(parked) {
        metrics.record_tls_outcome(live_handoff::tls::Endpoint::Server, outcome, elapsed);
    }
}

#[cfg(feature = "tls")]
fn retired(
    metrics: &live_handoff::telemetry::Telemetry,
    success: bool,
    elapsed: std::time::Duration,
) {
    metrics.record_tls_cleanup(live_handoff::tls::Endpoint::Server, success, elapsed);
}
```

Use `live_handoff_control_duration_nanoseconds_bucket{step="tls_server_promote_pause"}` for the distribution of inbound promotion pauses. `preflight`, `stage` and worker actions overlap. Adding worker durations double-counts time. Never subtract preparation from request latency. Use the original send-to-reply intervals and keep the [pooled and per-client tails](tls-measurements.md#interpret-the-samples) separate. A custom `tls::Observer` can implement the optional `observe_setup` callback to see preflight and accept alongside the original phases.

For example, a failed `tls_client_reauthorize` increments `live_handoff_control_errors_total{step="tls_client_reauthorize"}` without recording an activation. The [interruption tests](tls.md#interrupted-workers) check a failed commit on A and a timed-out exit wait on B. A dead worker may never flush a report. The test supervisor records the observed phases without manufacturing end-to-end pause samples for incomplete attempts. Never reopen a committed source based on a metric. An exit wait can overlap another socket's preparation. Compare the pause with the [observed client wait](tls-measurements.md).

To estimate pause p99 in milliseconds, keep the role and outcome separate. Scope the selector to the service and rollout you are observing.

```promql
histogram_quantile(0.99,
  sum by (step, le) (
    rate(live_handoff_control_duration_nanoseconds_bucket{
      step=~"tls_(server|client)_(promote_pause|rollback_pause|refused_pause)"
    }[5m])
  )
) / 1e6
```

This query interpolates within histogram buckets. The [traffic example](tls-measurements.md#interpret-the-samples) uses exact samples by nearest rank. Check sample counts alongside the estimate. No observations can mean no cutovers or a failure before service returned. Monitor `failed_attempt` and the setup errors separately.

## Read a canary and rollback

Each family below starts with `live_handoff_`. Counters are cumulative. Use interval changes during the rollout. A read can overlap a completion, so compare exact totals after work settles. Admission and recovery always use controller state and the service's ownership protocol.

These histograms sum nanoseconds across requests, including concurrent requests. Treat the sums as finite 64-bit counters. A service with many long-lived requests can accumulate much more handler time than elapsed wall time. Handle counter resets and wraparound in the collector.

| Family | Meaning |
| --- | --- |
| `requests_started_total{handler}` | Pinned exchanges by starting handler. Compare to completions after sampling settles. A forgotten guard leaves an unmatched start. |
| `members_removed_total{reason}` | Live roster departures by `left`, `cancelled` or `forgotten`. A cancellation removes the member once. A forgotten in-flight request fences the rollout. |
| `health_changes_total{health}` | Eligibility changes to `healthy`, `warming_up`, `insufficient_samples`, `error_limit` or `latency_limit`. A fresh window after an advance can return to warming up. The initial state contributes no change. |
| `requests_total{handler}` | All completed guards for `source` or `candidate`, including failures and cancellations. The original assignment wins even after rollback. |
| `failures_total{handler}` | Explicit failures plus guards dropped without `finish`. |
| `cancellations_total{handler}` | The dropped subset of failures. The affected member is disconnected. |
| `request_duration_nanoseconds{handler}` | Histogram of the same elapsed values in the handler's `Stats`. Includes host work, I/O and any wait while finishing. |
| `waves_total{selection}` | Accepted advances by `blue_green`, `canary`, `connections` or `group`. A preview leaves these unchanged. |
| `transitions_total{transition}` | Actual state changes. Pauses distinguish `manual_pause`, `error_pause`, `latency_pause` and `sample_pause`. Other values are `rollback`, `expired`, `sealed_expired`, `sealed`, `promoting`, `unconfirmed`, `promoted` and `fenced`. Polling does not repeat a transition. |
| `refusals_total{reason}` | Rejected configuration, selection, phase, health, partial wave, in-flight work, operation, disconnected member or exhausted ID space. A refused control also contributes to its step's error count. |

For a failure fraction, divide the change in failures by the change in requests for each handler. Include cancellations once. Treat a zero denominator as no evidence. This PromQL example groups replicas by handler. Scope both selectors to the deployment in a shared collector.

```promql
sum by (handler) (increase(live_handoff_failures_total[5m]))
/
sum by (handler) (increase(live_handoff_requests_total[5m]))
```

For a mean handler time in milliseconds, divide the increase in `request_duration_nanoseconds_sum` by the increase in `request_duration_nanoseconds_count`, then divide by 1,000,000. For a tail estimate use the cumulative buckets.

```promql
histogram_quantile(0.99,
  sum by (handler, le) (rate(live_handoff_request_duration_nanoseconds_bucket[5m]))
) / 1e6
```

The [rollout controller](rollout.md) checks the maximum latency, failure fraction and sample minimum in its own windows. A dashboard percentile over five minutes can miss a breach in one window. Inspect `rollout.status()` before authorizing a wave. Expiry and window rotation are observed when the controller next checks its clock.

## Follow the ownership decision

| Family | Meaning |
| --- | --- |
| `admissions_total{shape}`, `admission_errors_total{shape}` | New server or proxy flows accepted or refused by `stage` and `track`. A proxy counts as one logical flow. Resuming an existing flow adds no admission. |
| `control_duration_nanoseconds{step}` | Histogram including errors. The `_count` series counts attempts. A cached confirmation query adds no new wire attempt. |
| `control_errors_total{step}` | Attempts returning an error. Check the owner before any retry. |
| `gate_duration_nanoseconds{policy}` | Finalized source `Report.elapsed` under `handoff`, `drain` or `recycle`. Timing starts when the source attempts to close the gate and ends at commit or reopening. A rejected flow count is timed even if admission stays open. An earlier profile rejection gives no sample. An unresolved attempt may have no final duration. |
| `aborts_total` | A ready preparation explicitly aborted or dropped before a commit attempt. Inspect the owner's report and cache slot to establish successful restoration. |
| `workers_total{event}` | Workers `parked`, `park_refused` or `resumed`, plus `finished` or `dropped` outside a gate attempt. A refused park returns the original guard. A worker can park and later resume. |
| `gate_events_total{event}` | Admission changes through `draining`, `drain_timeout`, `parking` and `reopened`. `unconfirmed` fences A. Only the first matching reply records `confirmed`. |
| `cache_abandoned_total{shape}` | With ShardMap, a committed participant dropped before calling `activate`. An activation error is reported separately by its step. |
| `log_rejections_total{reason}` | With logging, rejected records by `full` or `disconnected`. The host owns draining and delivery. |
| `connections_total{outcome}` | `drained` and `lost_worker` during gate closure, `recycled` at commit, `handed_off` on the first matched ACTIVE reply. A drain timeout can leave some connections already drained. |
| `activations_total{shape}`, `reply_errors_total{shape}` | Successor activations for `server`, `proxy` or `listener` and the subset unable to send ACTIVE. A staged cache contributes only after activation. |

The `start_rollout` step measures controller construction. Subsequent rollout steps are `register`, `preview`, `advance`, `pause`, `rollback`, `fence`, `seal`, `promote` and `confirm_rollout`. Their clocks run under the routing lock. The caller can see a longer interval including lock acquisition. The request path reuses the admission and completion timestamps and records its histogram after releasing the lock.

Follow these steps to explain a long transfer.

| Step | Interval |
| --- | --- |
| `checkpoint`, `take_unread`, `flush_pending` | Capture a checkpoint, return saved input or flush the unsent tail. No payload is copied into diagnostics. |
| `prepare` or `prepare_cache` | Full source preparation, including startup and any abort cleanup. |
| `start_transport` | Validate, launch B and wait for its first readiness reply. A can still serve. |
| `quiesce`, `stage`, `await_ready` | Wait for workers, stage TCP descriptors and progress, then wait for B to accept the staged resources. |
| `connect_cache`, `stage_cache`, `import_cache` | Establish the cache channel, stage and send on A, run the host import on B. |
| `commit` or `commit_cache` | Commit and notify B. The cache variant includes `record_cache` for the journal write and sync. |
| `restore_cache`, `resume` | Record abort and restore the cache, return parked workers on A. A closed gate returns an empty vector. |
| `receive` or `receive_cache`, `activate_cache` | Accept in B. The cached participant must be activated separately before serving. |
| `confirm_transfer` | Wait for the matching activation reply. A repeated query after confirmation reads the saved result. |

Outer operations include their inner steps. Gate, source and successor intervals overlap. Adding them double counts time. Polling, immutable getters, application socket reads and writes, and host business logic produce no independent events. A status poll can discover a new phase or health state, which records that change once.

If the source times out on confirmation, keep it fenced. The successor may already own the service. Follow [recovery](recovery.md) and reconcile the same operation. A successful local send alone cannot prove the peer received it. Rollback of handler selection is available only before the binding transfer decision.

## Reproduce the checks

```sh
bash scripts/verify-package.sh --telemetry
```

The verifier builds independent A and B consumers from the packaged library and runs 23 cases in each of three configurations, changing only the observation features. It matches structured records to each process's histogram counts, sums and counters in the logging run. It compares replies and decisions, matches histogram sums to the service reports and checks successor activation. The [example host](../examples/common/host.rs) prints a final scrape on stderr. For one local case, run `cargo run --locked --features telemetry --example rollout -- cancel`.

| Case | What to reconcile |
| --- | --- |
| Canary and rollback | Five requests on A and two on B. Both TCP connections survive rollback. |
| Fail | Five completed guards and five replies. One B failure pauses rollout. The same TCP client next reaches A after rollback. |
| Recycle | Two tracked connections recycled. A refuses a late arrival and B accepts the next client. |
| Cancel | Five completed guards and four replies. One B cancellation accounts for one failure and an automatic pause. An advance is refused before rollback. |
| Promote | Five requests in A's controller. The successor answers the sixth request directly after the confirmed transfer. |
| Abandoned cache | A observes one unresolved transfer. B drops the committed participant without activating. A stays fenced. |
| Interrupted cache | A observes one unresolved transfer. B later activates and cannot send its reply to the exited source. The same client reads the retained value once. |

## Read a pause alongside client latency

The [TLS benchmark](tls-measurements.md#results) records the host's pause and the peer's round trip on the same workload. In the first [16-socket worker trial](tls-16-per-worker.jsonl), the inbound workers answered 996 requests during those sockets' preflights. With one group active across 256 sockets, the promotion pause p99 was **6.868 ms**. Pooled RTT p99 was **26.987 ms** and the p99 across individual connections’ p99s was **31.893 ms**.

Compare `tls_server_promote_pause` with `pause_ns` for server promotions. For request tails, compare `socket_p99_ns` across peers. Each connection has the same weight. Use `rtt_ns` for the pooled request distribution. `min_samples_per_socket` helps identify short trials in which a connection’s p99 may just be its maximum. Histogram sums divided by counts give means. For an estimated percentile, use [the bucket query](#tls-worker-steps). The [timing guide](latency.md) explains how these intervals differ from controller calls and request guards.

## Managed upgrades

Attach `control.with_telemetry(&metrics)` before the first [upload](management.md). Create the TCP gate with `control.upgrade(policy)`. The same handle observes management calls, routing and transfer. Use `control_duration_nanoseconds` and `control_errors_total` with the fixed labels `manage_upload`, `manage_prepare`, `manage_inspect`, `manage_advance`, `manage_pause`, `manage_rollback`, `manage_promote` and `manage_confirm`.

`manage_prepare` includes file checks, startup and readiness while A serves. `manage_promote` includes the nested transfer steps. Avoid adding nested durations together. Measure client round trips and individual socket pauses separately. The management history retains up to 64 accepted transitions in memory. Export it separately if needed. Metric labels never include a release, signature, deployment ID or operator.

## Worker group scheduling

Create a [plan](groups.md) with `metrics.schedule(operations, limit)`. The fixed `step` labels are `group_plan`, `group_start`, `group_commit`, `group_restored`, `group_unconfirmed`, `group_activated` and `group_stopped`. A poll that finds no slot records nothing. The commit step records the supervisor's decision to permit commit. It cannot attest to activation. These histograms time controller calls only. Continue measuring socket pauses separately. Failed calls increment `control_errors_total` for the same step.

Use `cargo run --locked --features logging --example groups` to inspect the [supervisor example](../examples/groups.rs). Its first group loses confirmation. The late restore fails, the second group activates and the third restores. Only a verified shutdown releases the first slot. The packaged comparison checks these decisions across plain, metrics and logging builds, including the order of the eleven records and the absence of an event when the plan is full.

## Service CPU windows

Use `Telemetry::supervisor` with `supervisor,telemetry`. The control histograms and error counters record `pool_start`, `pool_prepare`, `pool_park`, `pool_release`, `pool_recover`, `pool_abort` and `pool_stop`. Preparation runs while the source serves. Report it separately from the time a client spends waiting for a response. The [rolling example](supervisor.md) uses the same feature flags as an independent consumer.

Read `Supervisor::cpu_time()` at two settled pool boundaries, or read a dedicated service cgroup's cumulative CPU counter. Include the supervisor, standby and retiring workers. Exclude the workload generator. Use the same request count, pacing, CPU allocation, observation interval and process scope for a control without an upgrade and a trial with one.

```rust
use live_handoff::telemetry::{CpuWindow, Telemetry};
use std::{io, time::Duration};

fn added_cpu(metrics: &Telemetry) -> io::Result<f64> {
    // Arithmetic example using illustrative deltas from two 10-second windows.
    let wall = Duration::from_secs(10);
    let control = metrics.record_cpu(CpuWindow::Baseline, Duration::from_millis(2500), wall)?;
    let rolling = metrics.record_cpu(CpuWindow::Rollout, Duration::from_millis(2600), wall)?;
    Ok(rolling - control)
}
```

The example gives 25% and 26% of one core, an increase of **1 percentage point**. A multithreaded service can exceed 100%. The counters `live_handoff_cpu_nanoseconds_total` and `live_handoff_cpu_window_nanoseconds_total` use only `window="baseline"` and `window="rollout"`. Divide the increase in CPU time by the increase in wall time for each label and multiply by 100. Avoid averaging percentages from unequal windows. Keep each runtime's counter series distinct across process restarts.

The optional procfs sampler includes all supervisor threads and its waited children. Use it only for a dedicated supervisor. It reads each live worker separately at kernel clock-tick resolution. Long windows reduce the effect of quantization and read skew. A negative difference can occur due to workload variance. Use repeated pairs and keep the individual results.
