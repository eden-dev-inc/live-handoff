# What clients wait for

For the 0.5.0 candidate, compare [continuous TLS traffic](tls-measurements.md#results-from-the-050-candidate) with the [11 TCP trials](#tcp-comparison-for-050).

For a 0.4.0 run with exported handler, gate and control durations alongside client observations, see [the telemetry example](telemetry.md#a-measured-example). The 0.3.1 samples below retain their original configuration.

**A routing change, a request round trip and a process replacement have different clocks.** In the historical 0.3.1 two-client example, the median rollback call took **0.120 µs** and the first subsequent A reply took **20.300 µs**. A separate one-socket process replacement took **1.148 ms** from launch through confirmation. None of these numbers guarantees a bound on an application's longest pause.

[Run the rollout](deploy.md) · [Read the 11 trials](latency.csv) · [Service under load](#a-service-under-load) · [Measure your own service](#measure-your-own-service)

## Reproduce the examples

On Linux x86-64, start with the [prerequisites](deploy.md#rehearse-with-two-real-applications) and a clean checkout. Capture the output outside the checkout.

```sh
set -o pipefail
bash scripts/verify-package.sh --latency 2>&1 | tee ../live-handoff-timings.log
```

The script builds two independent release-mode applications against the unpacked package. It runs 11 trials with fresh connections and processes, checks the same seven replies each time, and runs a separate TCP echo measurement. Packaging and compilation finish before measurement. To see one canary without the echo test, use `--canary`.

The [sample data](latency.csv) was collected on 24 December 2026 with the 0.3.1 candidate source, Rust 1.93.0, rustix 1.1.7 and one physical CPU core with both hardware threads available. Two external applications at 1.0.0 and 2.0.0 used the same library and different handlers. TCP only, no TLS, cache, database or external network. Other jobs used separate cores on the host. These small samples illustrate how to interpret the output. Timing, scheduler noise and dependency resolution can vary.

## TCP comparison for 0.5.0

On 26 December 2026 we ran [11 trials](tcp-trials.csv) of the two-build canary and one-socket echo at the [same revision](https://github.com/eden-dev-inc/live-handoff/commit/b947c374b86dbba256c770dd875f29d2c8a990d6) as the [earlier TLS experiment](https://github.com/eden-dev-inc/live-handoff/blob/bb5c842581e62a5b7a627bcf53df18ef728a7887/docs/tls-measurements.md#inputs-and-data). This TCP run used two reserved physical cores on the same host and a 2,700 MiB memory cap. Each canary returned all seven expected replies exactly once. The measurements below use **microseconds**. Each range covers the 11 reported values for that field.

| Interval | Median µs | Range µs |
| --- | ---: | ---: |
| Start B | 716.986 | 693.296–744.367 |
| Advance the canary | 0.330 | 0.280–0.510 |
| First B round trip | 40.700 | 36.080–47.220 |
| Routing rollback call | 0.130 | 0.110–0.430 |
| First A round trip after rollback | 22.410 | 19.371–25.600 |
| Direct median | 25.400 | 25.251–29.690 |
| Direct p99 | 36.670 | 32.980–46.611 |
| Tracked A median | 25.630 | 25.380–29.851 |
| Tracked A p99 | 36.851 | 34.880–39.890 |
| Closed gate through commit | 62.220 | 51.651–73.691 |
| Launch through confirmation | 1022.199 | 945.078–1089.339 |
| Tracked B median | 25.541 | 25.090–29.891 |
| Tracked B p99 | 35.251 | 30.740–39.420 |

The routing call changes where the next request goes. It keeps both sockets on A. The echo experiment replaces the worker and sends no requests across that interval. For observed pauses with work in flight, see [the TLS trials](tls-measurements.md#results-from-the-050-candidate).

| Application | Build A SHA-256 | Build B SHA-256 |
| --- | --- | --- |
| `rollout` | `71ca8967034a5928685e0256ac1edcdc32e537e9999a573e97e331f97f7290fe` | `040bd573562958027c3628f2c2097b15e6d4160aa01f982156801ea6ff626b5f` |
| `measure` | `d0cef40b47f6c428b7aad646a4bd5b781aaa33dc648784767f65172b80c293e5` | `0e5c71267f379f3e744dc9fa8411e6bf8d02daaea120cf56d3a23c5c7f489be6` |

## Historical TCP measurements

The following canary and socket results use the 0.3.1 sample described above.

### Canary and rollback

The [rollout example](../examples/rollout.rs) keeps A in control of both TCP sockets. B is a child reached over a local pipe. Request 2 is waiting on A while the first B reply arrives. Request 5 still uses B. Rollback changes the choice for the next request. The client continues on the existing connection. Across 11 trials the two clients per trial received all **77 replies** exactly once.

The `canary_ns` line reports **nanoseconds**. Each table value is in **microseconds** (divide the printed value by 1,000). The range is the minimum and maximum across the 11 trials. The median is the sixth sorted observation.

| Field | Median µs | Range µs | Interval |
| --- | ---: | ---: | --- |
| `startup` | 723.346 | 698.946–758.757 | Start B until it returns its build identifier. A prepares B before selecting clients. |
| `advance` | 0.360 | 0.270–0.550 | One `advance` call after preview. No client request or health window is timed here. |
| `first_b_rtt` | 43.171 | 40.990–45.121 | First send to full reply for request 3, including A dispatching to B over the pipe. |
| `rollback` | 0.120 | 0.110–0.220 | One `rollback` call before ownership transfer. No wait for an already admitted exchange. |
| `first_a_rtt` | 20.300 | 20.190–20.481 | First send to full reply for request 6, on the same fast client after rollback. |

The timers use a local monotonic clock. Sub-microsecond calls include measurement overhead. The round trip starts immediately before writing the request and ends when the client has read its complete reply. Logs, a human decision, time until the next request and any preceding wait for a safe boundary fall outside it. A request already admitted to B can finish on B after rollback. See [the executable rollback check](deploy.md#4-verify-rollback-with-a-request-still-running).

### One TCP socket across process replacement

The [measure example](../examples/measure.rs) first measures a direct one-byte echo on a separate socket. Then it measures a tracked worker on A, transfers the same tracked socket once and measures B. Each window discards 256 warmups and times 4,096 acknowledged requests with TCP_NODELAY. For each sorted window the example reads zero-based positions 2,048 and 4,055. The table takes the median of each reported statistic over 11 runs.

| Window | Median of medians µs | Median of p99s µs |
| --- | ---: | ---: |
| Direct echo | 30.561 | 41.321 |
| Tracked on A | 30.590 | 39.710 |
| Tracked on B | 30.490 | 39.531 |

| Replacement timer | Median µs | Range µs | Interval |
| --- | ---: | ---: | --- |
| Closed gate through commit | 104.571 | 93.531–113.501 | Closing admission and parking the worker through committing the staged socket and dropping the old handles. |
| Launch through confirmation | 1148.271 | 1074.460–1245.551 | Before `prepare` through the successor acknowledgment, including the closed-gate interval. |

**Do not add these durations.** The gate interval is inside the launch interval. The echo client sends no request during the transfer, so this test cannot tell you how long a request arriving mid-transfer would wait. To answer that question, keep clients sending through the change.

## A service under load

A separate experimental Eden Sphinx trial used the earlier `native-handoff` 0.3.0 integration. It measured an installed HTTP/1.1 service handling synthetic GETs over mutually authenticated TLS. The service coordinated seven participants and used an in-memory decision record. These measurements describe the whole service. The standalone library example transfers a single server flow or one proxy pair.

Each case below ran once on a fresh Linux VM with two virtual CPUs, 6 GiB RAM, a one-CPU service quota and a 2 ms target delay between a reply and the next request. The replacement was a version-only test build. All original connections survived. No duplicate or missing effects were observed. Each row is an independent operation. All times are **milliseconds**.

| Scenario | Clients | GETs | Prepare | Apply | Longest silence | All waiting during that silence | p99 of per-client worst RTT |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Direct | 1 | 4,317 | 4,590.570 | 1,897.597 | 78.742 | 76.632 | 76.632 |
| Direct | 256 | 119,438 | 7,447.149 | 3,124.177 | 370.808 | 367.794 | 380.611 |
| Canary then promote | 256 | 92,541 | 6,190.817 | 3,123.300 | 318.290 | 315.291 | 381.193 |
| Direct | 4,096 | 221,296 | 24,006.130 | 6,105.840 | 4,084.164 | 4,060.604 | 4,351.394 |

* **Prepare and apply** are full command durations. The service kept responding during much of both commands. For example, 51,739 replies completed during the 256-client direct preparation.
* **Longest silence** measures the largest gap between replies across all clients during apply. **All waiting** measures the part of that gap when every connection had an unanswered GET. At 4,096 clients that interval was 1,907.081 ms before parking finished, 1,324.487 ms through final acknowledgment and 829.036 ms until the first reply. Scheduling is included.
* **Per-client worst RTT** takes each client's longest send-to-reply time, then the lower-order p99 across clients. A global gap is shared. A particular client's wait can start earlier or finish later.
* **Canary** advanced from 25 of 256 connections to all 256. The table measures final promotion after both waves. A separate 256-client pre-commit abort took 2,772.052 ms for the command. A kept ownership and restarted as the selected build. That command includes work beyond the in-memory routing rollback.

Do not infer that the canary makes the final handoff faster from a single comparison. At 4,096 connections even the pre-upgrade p99 was 483.351 ms. A surviving connection can still exceed its caller's deadline.

## Measure your own service

1. Use your expected concurrency and request mix. Include a slow exchange, an idle client and a continuously active client. Collect a baseline with no upgrade.
2. Use a monotonic clock per observer. Record request send and reply completion on each client. Record prepare, wave change, rollback, last old-owner work, commit and activation on the host. Compare intervals on one clock or document clock alignment.
3. Count started, completed, timed-out, duplicate and missing requests, application effects, reconnects and unresolved outcomes. Retain timeouts in the report even when there is no reply. Avoid logging request bodies or client identities.
4. Report the longest reply spacing per connection, longest gap across the service, request RTT distribution and the part of each gap with work outstanding. Idle time between requests can inflate reply spacing. Compare matched before, during and after windows.
5. Rehearse healthy promotion and rollback separately. Check which build handles the next request and who owns resources after restart. Stop expansion if your error, latency or ownership checks fail. Follow the [rollback decision table](deploy.md#5-transfer-ownership-or-recover).
