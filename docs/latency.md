# What clients wait for

When choosing a group size, compare the p99 pause across sockets and the p99 request latency of individual connections first. Among settings that meet both budgets, prefer the shorter rollout. Keep the same peer count, load, CPU budget and binaries across comparisons.

For a rolling TCP upgrade, compare the moving worker and its peer separately. We split 4,096 loopback connections evenly between two workers and sent one request per socket every 200 ms. The moving worker’s request latency rose from 3.638 ms in the control to **53.033 ms** during deployment. Its peer went from 5.059 ms to **2.859 ms**. Each figure is the median of three trials using the per-connection p99 method below. The [matched results](supervisor.md#results) also show first replies and added CPU as percentage points of one core.

A deployment has several clocks. Use the one that answers your question.

| Question | Measure | Start and finish |
| --- | --- | --- |
| How long do slower clients wait? | `socket_p99_ns[2]` | Compute p99 RTT separately for each socket, then take the p99 across those values. |
| How long did the client wait? | Request round trip (RTT) | Start sending one request until its complete, verified reply arrives. |
| How long was this socket unavailable to the worker? | Socket pause | Remove the socket from dispatch on A until the selected owner registers it for service. |
| How long did the rollout take? | Traffic window | Issue the first worker command until every socket in the last group has returned two replies after the decision. |
| How long did a routing change take? | Controller call | Enter `advance` or `rollback` until it returns. Requests already admitted keep their handler. |

In the [TLS benchmark](tls-measurements.md#results), promoting 4,096 inbound connections in 256 groups with one slot took **135.959 seconds**. The p99 socket pause was **7.733 ms**. The p99 request RTT was **210.855 ms**, compared with **173.149 ms** under steady traffic. With two slots, that rollout took **73.502 seconds** with a p99 pause of **22.773 ms** and a p99 RTT of **284.324 ms**. The corresponding p99s across individual connections’ request tails were **330.344 ms** and **375.778 ms** respectively. Each setting ran once on two physical cores. A client deadline needs to accommodate the full request.

A can keep serving during [live preparation](tls.md#authenticate-while-serving). We include that work in the traffic window. We start the pause clock only when dispatch stops for that socket. If preparation slows requests through CPU contention, those delays still appear in RTT. Never subtract setup time from a client observation or add percentiles from overlapping phases.

## Reproduce the examples

For traffic that continues across replacement, follow the [TLS workload instructions](tls-measurements.md#reproduce-the-run). They include separate server and client results, a matched steady run and a deliberately slow request.

For a local plain TCP comparison, start with the [Linux prerequisites](deploy.md#rehearse-with-two-real-applications) and a clean checkout. Write the log outside the checkout.

```bash
set -o pipefail
bash scripts/verify-package.sh --latency 2>&1 | tee ../live-handoff-timings.log
```

The script builds two release-mode applications against the unpacked package. It runs 11 trials with fresh processes and connections. Use `--canary` for just one routing demonstration.

### Canary and rollback

The [rollout example](../examples/rollout.rs) keeps both sockets on A. B handles selected requests over a local pipe. In the `canary_ns` line, all times use nanoseconds.

| Field | Interval |
| --- | --- |
| `startup` | Launch B until it returns its build identifier, before any selection. |
| `advance` | Change routing for future requests after preview. |
| `first_b_rtt` | Send request 3 until the first B reply arrives, including dispatch through A. |
| `rollback` | Change routing back to A for future requests. |
| `first_a_rtt` | Send request 6 until the same client receives the first A reply after rollback. |

An exchange already admitted to B can finish there after rollback. See [rollback with a request in flight](deploy.md#4-verify-rollback-with-a-request-still-running).

### One TCP socket across process replacement

The [measure example](../examples/measure.rs) compares a direct one-byte echo on a separate socket with a tracked socket on A and then B. Each window discards 256 warmup replies and times 4,096 acknowledged round trips.

The closed-gate interval runs from stopping admission through commit. The launch-to-confirmation interval includes that gate interval. The client sends no requests during transfer, so this example cannot measure the delay for a request arriving mid-transfer.

## Measure your own service

1. Use your expected concurrency and request mix. Include a slow exchange, an idle client and a continuously active client. Collect a baseline with no upgrade.
2. Use a monotonic clock per observer. Record request send and reply completion on each client. Record prepare, wave change, rollback, last old-owner work, commit and activation on the host. Compare intervals on one clock or document clock alignment.
3. Count started, completed, timed-out, duplicate and missing requests, application effects, reconnects and unresolved outcomes. Retain timeouts in the report even when there is no reply. Avoid logging request bodies or client identities.
4. Report the longest reply spacing per connection, longest gap across the service, request RTT distribution and the part of each gap with work outstanding. Idle time between requests can inflate reply spacing. Compare matched before, during and after windows.
5. Rehearse healthy promotion and rollback separately. Check which build handles the next request and who owns resources after restart. Stop expansion if your error, latency or ownership checks fail. Follow the [rollback decision table](deploy.md#5-transfer-ownership-or-recover).
