# Measure a TLS upgrade under traffic

A grant covers one endpoint. An inbound TLS server and an outbound TLS client follow the same ownership checks. The successor cannot serve until the source **process** has exited. A slow exchange on one connection can therefore delay other committed connections in that process. Connections on a different source can keep serving. This is separate from switching a [request handler](rollout.md) while the original host keeps the sockets.

[Read the results](#results-from-the-050-candidate) · [Download the trial data](tls-trials.jsonl) · [Compare plain TCP](latency.md#tcp-comparison-for-050)

## Reproduce the run

Use Linux x86-64, the [TLS example prerequisites](tls.md#try-both-roles) and a clean Git checkout. Reserve enough CPU, file descriptors, tasks and memory for the workload. Start with the small case. The launcher builds two release applications against the unpacked packages and runs one OpenSSL peer per loopback connection. It uses fresh local test identities. It never contacts an application server.

```bash
set -o pipefail
results=$(mktemp -d)
bash scripts/verify-package.sh --tls-latency --connections 1 256 --trials 3 \
  --per-client "$results/clients.jsonl" | tee "$results/run.log"
grep '^{' "$results/run.log" > "$results/run.jsonl"
```

Use a new absolute output path for each run. For the larger comparison, run the same command with `--connections 4096 --trials 1`. For a short functional run use `--connections 1 8 --group-size 4 --trials 1`. Use `--roles server` or `--roles client` to select one side. Run [the separate TCP comparison](latency.md#reproduce-the-examples) for 11 trials of the canary, rollback call and one-socket echo.

The [driver](../scripts/measure-tls.py) keeps one request outstanding per connection. After a full mutually authenticated handshake and an initial application reply, the listener closes. Every client completes at least eight warmup round trips. Each eight-byte sequence must come back in order with the correct build marker. After the last reply a TLS close alert is required on every original socket. Wrong ownership, missing or repeated replies, timeout or closure fail the run. The driver stops on the first failure and writes an incomplete row. A selector timeout counts every stalled peer seen at that check. A worker or control channel timeout does not establish a client count. A skipped or repeated sequence records the first detected violation. Omitted counts are unknown.

## What the workers do

The [worker](../examples/common/tls_load.rs) serves a group of up to 64 connections by default. There are two distinct builds per group. They reuse their own configuration and prepare the local control sockets before timing. The source serves round-robin until the supervisor starts that group. Up to four lanes finish one request per endpoint and call prepare. Each receiver waits in its own blocking thread until the grant is resolved. The application uses the existing rustix transport dependency to receive dormant descriptors from its test supervisor.

| Run | Action |
| --- | --- |
| Promotion | Each source commits once it can. The process exits after every member has committed. Each receiver verifies exit and authorization, installs the endpoint and answers its first request. The group then resumes round-robin service on B. |
| Baseline | A keeps serving without a transfer. The driver follows the preceding promotion's group durations, advancing on the next reply. |
| Rollback | A rolls back each prepared transfer and continues on the same sockets. B never serves. Its wait for a commit ends with a closed channel. |
| Slow probe | Once per role at 256 connections, delay one application reply by 250 ms on the last member of the first group. Otherwise follow promotion. Keep this observation separate from ordinary runs. |

Only one group changes at a time. The next starts after every member of the active group has returned **two** replies from the selected owner. This includes the wait for the rest of the group to finish after the first individual reply. There is no deliberate wait after commit. The [ownership example](tls.md#try-both-roles) separately checks exclusion by holding the old worker alive for 50 ms.

At 4,096 connections and group size 64, provision for 64 pairs of worker processes, up to 64 receiver threads and four source lanes in the active group, plus the driver and launch tools. Allow for over 4,500 descriptors in the driver. It can raise its soft limit up to the existing hard limit. Reducing group size shortens the shared exit dependency but requires more processes.

## Interpret the samples

The first JSON object records both executable digests, the peer software, available logical CPUs, file descriptor limit and warmup count. Later objects describe independent trials. All timing fields ending in `_ns` use nanoseconds. The driver uses one monotonic clock. Stage measurements use the respective worker's monotonic clock.

- `window_ns` spans the first command through the final group's response boundary. `wave_ns` contains each group's duration. Setup, handshakes and final shutdown are outside that window.
- `worst_rtt_ns` takes the longest request round trip on each connection, then reports p50, p95, p99 and maximum across connections by nearest rank. `worst_spacing_ns` uses each connection's longest gap between replies. Client samples cover replies completed in the window. They include the request already outstanding when measurement starts and exclude replies during final drain. The separate per-client file reports those four percentiles over each client's own round trips.
- `first_after_ns` measures time from each group's command to each member's first reply from the selected owner. `first_after_rtt_ns` measures only that request. `neighbors_first_after_ns` restricts the first clock to the first group's members other than its last one, the delayed connection in the slow probe. All three use the same nearest-rank percentiles. Baselines have no owner decision. The per-client file uses a zero-based enrollment index.
- `all_waiting_ns` is the longest interval from completion of the latest send until the next observed reply while every client has an unanswered request. `group_waiting_ns` restricts the calculation to the active group. Both include scheduling and the single Python event loop. A reply may already be queued in the kernel.
- `other_replies_first_group` counts replies from all other groups during the first wave. `commits_before_slow_reply` counts successful source commit signals observed before writing the delayed response. `exit_max_ns` is the largest receiver wait for source exit in the trial.
- Each `*_sum_ns` totals a [control step](telemetry.md#tls-worker-steps) over all endpoints. Several steps overlap across workers. Dividing by the connection count gives a mean per attempt for these successful trials. Adding phase sums would double-count work.
- `measured_replies` counts replies observed in the window. `verified_replies` also includes warmup traffic and final outstanding exchanges. It excludes the enrollment exchange. All checks must pass before a trial reports success.

The harness enables metrics and exports them locally at shutdown. The source writes its report before exit, so the exit wait and observed client delays include that work. It reconciles counts and expected error steps for each process. Logging stays off in the timing run. Use `bash scripts/verify-package.sh --tls` to check structured logs and queue pressure separately. Compare baseline and transfer under the same conditions. These measurements cannot predict a deadline on another host.

## Results from the 0.5.0 candidate

**The new worker waits for the whole old process to exit.** At 256 connections the median server promotion took 1.673 seconds across four groups. The p99 of individual clients' worst round trips was 403 ms. The median of the longest intervals with everyone waiting was 56 ms. Steady service also has stalls. Compare the baselines before budgeting a timeout.

Across both roles, 44 trials used 29,714 connections in total, including the two slow probes. The driver checked 21,807,763 numbered replies, of which 21,540,337 completed inside the measurement windows. There were **zero timeouts, reconnects, missing replies or duplicate replies**. Every original socket closed cleanly.

All times below are in **milliseconds**. The one-connection and 256-connection cases each use three trials per role and action, with one separate slow probe per role at 256. For each trial, take each connection's longest round trip, then find the listed percentiles across connections. At one connection those percentiles coincide. **All waiting** is the longest observed interval with all requests outstanding. **Window** covers all groups. For repeated trials each timing column shows the median of the three trial statistics, except **Peak**, which is the largest individual RTT across all trials. **Replies** sums in-window replies across the runs in that row. The steady run follows the duration of the preceding promotion.

### One connection

| Role | Run | Replies | Worst RTT | Peak | All waiting | Window |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| server | Steady | 3,415 | 0.071 | 0.096 | 0.054 | 50.641 |
| server | Promote | 12 | 50.236 | 52.874 | 50.210 | 50.601 |
| server | Roll back | 12 | 47.125 | 48.779 | 47.094 | 47.445 |
| client | Steady | 3,083 | 0.155 | 0.312 | 0.072 | 48.329 |
| client | Promote | 12 | 47.962 | 48.194 | 47.931 | 48.292 |
| client | Roll back | 12 | 47.631 | 47.655 | 47.600 | 47.937 |

The timing mode has no 50 ms hold. At one connection the source spent most of the pause in preparation, even for a rollback. There is no other client to serve while this happens.

### 256 connections

| Role | Run | Replies | p50 | p95 | p99 | Peak | All waiting | Window |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| server | Steady | 195,004 | 7.952 | 8.134 | 8.161 | 8.299 | 0.217 | 1673.343 |
| server | Promote | 91,654 | 280.309 | 376.332 | 403.276 | 409.114 | 56.051 | 1673.244 |
| server | Roll back | 95,216 | 284.146 | 376.456 | 386.864 | 409.026 | 31.052 | 1643.741 |
| client | Steady | 199,070 | 13.890 | 16.384 | 18.021 | 35.329 | 0.487 | 1692.212 |
| client | Promote | 94,736 | 285.964 | 378.870 | 399.959 | 417.713 | 21.026 | 1692.163 |
| client | Roll back | 85,660 | 284.888 | 379.369 | 393.051 | 403.403 | 40.048 | 1638.170 |

The four independent worker pairs serve 64 connections each. Only the active group shares its source exit condition. In the first wave of each normal server promotion, the other three groups returned at least 6,933 replies.

On the server, the rollback call took 0.017 ms per prepared endpoint on average in the median trial. The median RTT of the first request answered after rollback was 10.521 ms. The p99 of each connection's worst RTT reached 386.864 ms. The example answers one request on each recovered socket, then moves on to the next socket in that lane. Even a client that gets its first reply quickly can wait for all lanes to finish before its next reply.

### One slow exchange

Delaying the last connection's reply by 250 ms left 63 earlier commits waiting for the same source to exit, in both roles. **Ordinary** and **Delayed** measure the median time from the first group command to the first B reply on the 63 other connections in that process. The ordinary column summarizes three promotions. The delayed column, the longest receiver exit wait in that run and replies from other groups in its first wave come from one probe per role.

| Role | Early commits | Ordinary | Delayed | Max exit wait | Other replies |
| --- | --- | ---: | ---: | ---: | ---: |
| server | 63 | 405.811 | 615.489 | 461.468 | 15,059 |
| client | 63 | 412.704 | 607.367 | 407.148 | 15,523 |

A separate worker limits the number of connections sharing this wait. Moving a customer first within one shared process cannot make its committed connection independently available on B. For a canary where A must keep serving the remaining connections, use [request routing](rollout.md) or plan separate source processes before the deployment.

### 4,096 connections

| Role | Run | Replies | p50 | p95 | p99 | Peak | All waiting | Window |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| server | Steady | 1,997,664 | 137.631 | 138.039 | 138.206 | 138.278 | 12.887 | 56323.391 |
| server | Promote | 1,563,722 | 332.798 | 420.900 | 515.248 | 532.025 | 69.049 | 56322.643 |
| server | Roll back | 6,760,273 | 2021.223 | 2627.334 | 2737.843 | 2885.306 | 79.057 | 203089.766 |
| client | Steady | 1,994,200 | 144.016 | 149.865 | 149.928 | 149.940 | 12.363 | 56746.529 |
| client | Promote | 1,531,815 | 336.877 | 438.841 | 507.753 | 558.173 | 70.844 | 56743.002 |
| client | Roll back | 6,841,313 | 2059.928 | 2671.823 | 2773.064 | 2920.766 | 71.479 | 207548.487 |

There was one trial per role and action, with 64 sequential groups. Even the steady baseline has substantial tail latency. These timings include the driver and a round-robin application sharing two physical cores. The full deployment window includes many replies from other groups. These results describe one loopback setup and do not establish a production downtime bound.

The 4,096-connection server rollback is the clearest example of a long wait. Its p99 of worst RTTs reached **2,737.843 ms**. The pre-commit rollback call averaged 0.018 ms per socket. In this example each of the four source threads handles 16 sockets in turn. After recovering a socket it waits for the next request and sends one reply before moving on. Normal service on those sockets resumes only once all four threads finish. The p99 of the first marked request RTT was 234.782 ms. Later requests and the wait to enter a lane also matter.

If your service has a tight deadline, measure how soon each rolled-back socket rejoins normal service. Test with the actual request rate and scheduler. A successful ownership check alone says nothing about that deadline.

### Where promotion time went

Each step is the mean time per endpoint in one promotion, summarized by the median across repeated trials. The last column uses the longest exit wait in each trial. Source preparation overlaps the receiver's staging work. A receiver can start staging while its source thread is still working on another connection. Adding the columns would count concurrent work more than once.

| Role | Sockets | Prepare | Commit | Stage | Await commit | Wait for exit | Recheck | Activate | Max exit wait |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| server | 1 | 49.002 | 0.009 | 48.999 | 0.041 | 0.738 | 0.073 | 0.007 | 0.738 |
| server | 256 | 21.814 | 0.009 | 273.777 | 2.654 | 108.702 | 0.093 | 0.007 | 291.448 |
| server | 4,096 | 13.607 | 0.012 | 367.486 | 1.935 | 118.203 | 0.093 | 0.007 | 286.094 |
| client | 1 | 47.035 | 0.007 | 47.037 | 0.031 | 0.661 | 0.064 | 0.004 | 0.661 |
| client | 256 | 21.871 | 0.010 | 276.894 | 2.752 | 106.085 | 0.095 | 0.007 | 307.958 |
| client | 4,096 | 13.506 | 0.016 | 372.798 | 1.816 | 117.862 | 0.096 | 0.007 | 254.859 |

The short commit and activate calls do not represent the whole pause. With many connections, separately examine queueing before each source offer and the shared wait after commit. See the [step definitions](telemetry.md#tls-worker-steps) to instrument your own service.

### Inputs and data

The [trial data](tls-trials.jsonl) lists the application digests and every run in order. A line with `worker_sha256` identifies builds A and B for the following trials. The first pair covers 1 and 256 connections and the second covers 4,096. Each invocation built fresh binaries from the same [source revision](https://github.com/eden-dev-inc/live-handoff/commit/b947c374b86dbba256c770dd875f29d2c8a990d6).

Collected on 26 December 2026 using Linux 6.8 x86-64, AMD Ryzen 9 3950X, two reserved physical cores with four hardware threads, a four-CPU quota, a 4,800 MiB memory cap and a 256-task limit. Other jobs used separate cores. The driver had a descriptor limit of 1,024 in the repeated run and 4,544 in the scale run. Rust 1.93.0 release builds used rustix 1.1.7, aws-lc-rs 1.20.0 and fast-telemetry 0.11.0. The peer used Python 3.12.3 and OpenSSL 3.0.13.

These SHA-256 digests identify the measured packages. The final documentation and a correction to reporting on failed trials came later. The worker code and successful trial paths are unchanged.

| Archive | Bytes | SHA-256 |
| --- | ---: | --- |
| `live-handoff-0.5.0.crate` | 165,128 | `62e4038556bef70f3f32426ad86826b82ed82816dbf9b1a66d734b1228097166` |
| `live-handoff-rustls-0.1.2.crate` | 406,862 | `a64eb81ee20b2d96fef694b36b3f1ae97e66852d64c5569a23515e3891b08de4` |

See [the TCP results](latency.md#tcp-comparison-for-050) for the canary decision and the separate TCP replacement.
