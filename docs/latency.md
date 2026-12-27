# What clients wait for

A deployment has several clocks. Use the one that answers your question.

| Question | Measure | Start and finish |
| --- | --- | --- |
| How long did the client wait? | Request round trip (RTT) | Start sending one request until its complete, verified reply arrives. |
| How long was this socket unavailable to the worker? | Socket pause | Remove the socket from dispatch on A until the selected owner registers it for service. |
| How long did the rollout take? | Traffic window | Issue the first worker command until every socket in the last group has returned two replies after the decision. |
| How long did a routing change take? | Controller call | Enter `advance` or `rollback` until it returns. Requests already admitted keep their handler. |

In the [0.6.0 TLS benchmark](tls-measurements.md#results), promoting 4,096 inbound connections in 64 successive groups took **52.676 seconds**. The p99 socket pause was **16.947 ms**. During that run, the p99 request RTT was **357.292 ms**, compared with **170.630 ms** under steady traffic. A client deadline needs to accommodate the full request.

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
