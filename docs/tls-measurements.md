# Measure a TLS upgrade under traffic

An upgrade can take seconds while requests keep flowing. Measure **request latency** on the peer and **handoff pause** on each socket. Live preparation belongs to the total operation. It affects the latency numbers only through delays that a request actually experiences, such as CPU contention.

A committed TLS endpoint still needs its source process to exit. The [split API](tls.md#authenticate-while-serving) lets A wait for slow exchanges while continuing to serve its neighbors. Different workers can exit independently. A service that needs reversible per-request switching can [route requests](rollout.md) without moving the TLS owner.

[Read the results](#results-from-the-050-candidate) · [Earlier trial data](tls-trials.jsonl) · [Compare plain TCP](latency.md#tcp-comparison-for-050)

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

The [example worker](../examples/common/tls_load.rs) serves up to 64 sockets per process by default. Two builds run for each group. Before timing they load their configuration, connect private control sockets and complete application TLS enrollment. When the supervisor sends grants, up to four lanes on A run `preflight` while the dispatcher keeps answering the same connections. Each receiver on B waits in its own thread. A keeps its neighbors live until the group's controls are warm.

In a transitioning group the dispatcher polls for readable owners between control messages. A free transfer lane asks for one owner at a time. At a completed request boundary A removes that owner from dispatch, captures fresh state and waits for B's readiness. An activated or recovered owner can rejoin service as soon as its own decision allows it. Stable groups use round-robin service. This echo workload has one complete, fixed-size request in flight on every connection. Use a bounded, nonblocking application parser for peers that can send incomplete frames or go idle.

| Run | Action |
| --- | --- |
| `promote` | A commits each prepared socket and exits after its last commit. Each B checks exit and authorization, activates, flushes and registers its own socket. |
| `baseline` | A keeps serving. The driver follows each preceding promotion wave's duration and advances on the next reply. |
| `rollback` | A cancels each offer and immediately registers the returned owner. B sees a closed channel while awaiting commit and never serves. |
| `slow` | Hold one final application request open for 250 ms. A keeps serving its neighbors until that request finishes, then promotes the group. |
| `slow-rollback` | Apply the same delay but let the other connections roll back and resume independently during it. |

The two slow probes run once per role at 256 connections on the last member of the first group. The remaining groups run the corresponding ordinary action. Only one group changes at a time. The supervisor starts the next group after seeing **two** post-decision replies on every socket in the current group. The [functional ownership test](tls.md#try-both-roles) separately holds A alive for 50 ms after commit. The timing driver has no such hold.

At 4,096 connections and group size 64, allow for 64 pairs of processes, up to 64 receiver threads and four source lanes in the active group, plus the driver and launch tools. The driver needs over 4,500 file descriptors and can raise its soft limit up to its existing hard limit. A smaller group reduces the shared exit dependency and requires more processes.

## Interpret the samples

The driver emits JSON lines. Schema 2 starts each run with both executable digests, peer versions, CPU and descriptor limits and warmup count. All fields ending in `_ns` use nanoseconds. The four entries of each distribution are **p50, p95, p99 and maximum** by nearest rank. Keep the following clocks separate.

| Field | Population and interval |
| --- | --- |
| `rtt_ns` | Every measured request pooled across clients, from the start of its send to receipt of the complete reply. Only replies arriving in the window count, including requests already in flight at its start. |
| `worst_rtt_ns` | One maximum round trip per socket. Its p99 answers how long a particularly affected client waited at worst. It weights each connection equally. |
| `worst_spacing_ns` | Each connection's largest interval between successive replies, including time to send the next request. |
| `setup_ns` | One source preflight per socket, from starting control authentication to a usable channel. A can serve throughout. `live_replies` counts replies during that socket's setup and `live_sockets` counts sockets with at least one. |
| `boundary_wait_ns` | Time between control readiness and parking. Includes any remaining live work and waiting for a lane. |
| `pause_ns` | One interval per socket from removal from dispatch on A until registration on the selected owner. Includes final capture and decision. Promotion also includes required process exit, reauthorization, installation, flush and scheduling. |
| `decision_ns`, `exit_ns`, `activate_ns` | Per-socket time from parking through the source decision, B's wait for source exit and B's installation time, respectively. Only promotions have the last two. |
| `cleanup_ns` | One interval per retired worker to reap it and close its supervisor channel after the traffic window. Required source exit stays inside each promotion pause. |
| `first_after_ns`, `first_after_rtt_ns` | Time from that group's command to each socket's first post-decision reply, and the actual round trip of that request. `neighbors_first_after_ns` restricts the former to the first group's other members. |
| `wave_ns`, `window_ns` | The ordered list of group durations and the entire observation window from the first command through the final group's second replies. Both include live preparation. |

The driver and both workers use the same Linux `CLOCK_MONOTONIC` in one time namespace for cross-process intervals. The supervisor pairs events by enrollment order. It rejects missing, inverted or double-owner timelines. A worker reports its own [control steps](telemetry.md#tls-worker-steps) with a local monotonic timer. `*_sum_ns` sums one step across a trial. The steps overlap. Do not add the sums or subtract setup from a client's wait.

- `all_waiting_ns` is the longest interval from completion of the latest send until the next observed reply with every client waiting. `group_waiting_ns` restricts it to the active group. Both include scheduling and the single Python event loop. A reply may already be queued in the kernel.
- `other_replies_first_group` counts replies from other groups in the first wave. During a slow request, `sibling_replies_during_slow` counts neighboring replies on the same source and `resumed_siblings_during_slow` counts distinct neighbors that already answered after rollback. `commits_before_slow_reply` counts earlier commits on that source.
- `read_waits` counts nonblocking reads that needed more socket activity before the full application reply was available, including warmups and final outstanding replies. TLS control traffic alone can wake a reader. The driver keeps the partial frame and original send timestamp while serving other peers. It never resends an application request. A blocked or failed send aborts the run.
- `verified_replies` includes warmups and final outstanding exchanges but excludes enrollment. `measured_replies` counts only replies observed in the window. The optional per-client file gives each socket's sample count, own RTT distribution and individual timing observations. A baseline has no pause or decision.

Metrics stay enabled. Workers export at shutdown. The exiting source's reporting cost counts toward the wait for exit. After the window the supervisor returns the measured outcomes to the surviving worker and reconciles counts, expected errors, pause sums and cleanup against its export. Logging stays off in these runs. Run `bash scripts/verify-package.sh --tls` for structured logs and queue pressure.

## Results from the 0.5.0 candidate

The following historical measurements used the **one-call** path before live preflight. Use the [original driver and method](https://github.com/eden-dev-inc/live-handoff/blob/bb5c842581e62a5b7a627bcf53df18ef728a7887/docs/tls-measurements.md) to reproduce those numbers. The current driver above emits additional distributions.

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
