# Measure a TLS upgrade under traffic

An upgrade can take seconds while requests keep flowing. Measure **request latency** on the peer and **handoff pause** on each socket. Live preparation belongs to the total operation. It affects the latency numbers only through delays that a request actually experiences, such as CPU contention.

A committed TLS endpoint still needs its source process to exit. The [split API](tls.md#authenticate-while-serving) lets A wait for slow exchanges while continuing to serve its neighbors. Different workers can exit independently. A service that needs reversible per-request switching can [route requests](rollout.md) without moving the TLS owner.

[Read the results](#results-from-the-050-candidate) · [Download the trials](tls-live-trials.jsonl) · [Earlier trial data](tls-trials.jsonl) · [Compare plain TCP](latency.md#tcp-comparison-for-050)

## Reproduce the run

Use Linux x86-64, the [TLS example prerequisites](tls.md#try-both-roles) and a clean Git checkout. Reserve enough CPU, file descriptors, tasks and memory for the workload. Start with the small case. The launcher builds two release applications against the unpacked crate and runs one OpenSSL peer per loopback connection. It uses fresh local test identities. It never contacts an application server.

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
- `read_waits` counts nonblocking reads that needed more socket activity before the full application reply was available, including warmups and final outstanding replies. TLS control traffic alone can wake a reader. The driver keeps the partial frame and original send timestamp while serving other peers. The [partial-reply test](../tests/tls_traffic.py) withholds a reply fragment until another peer progresses and checks that the original timer survives. It never resends an application request. A blocked or failed send aborts the run.
- `verified_replies` includes warmups and final outstanding exchanges but excludes enrollment. `measured_replies` counts only replies observed in the window. The optional per-client file gives each socket's sample count, own RTT distribution and individual timing observations. A baseline has no pause or decision.

Metrics stay enabled. Workers export at shutdown. The exiting source's reporting cost counts toward the wait for exit. After the window the supervisor returns the measured outcomes to the surviving worker and reconciles counts, expected errors, pause sums and cleanup against its export. Logging stays off in these runs. Run `bash scripts/verify-package.sh --tls` for structured logs and queue pressure.

## Results from the 0.5.0 candidate

These are historical measurements from the two-package build identified below. Rerun the workload against your application and the embedded 0.6.0 profile before setting a latency target.

With one inbound connection the median of the longest promotion requests fell from **50.236 ms to 1.197 ms**. A kept serving during setup. At 256 inbound connections the p99 of each socket's longest wait fell from **403.276 ms to 135.293 ms**. For those promotions, the per-socket pause p99 was **14.318 ms** and the pooled request p99 was **90.470 ms**.

At 4,096 inbound connections, rollback pause p99 was **2.086 ms**. The p99 of each socket's longest wait was **509.999 ms**, down from **2,737.843 ms** in the earlier experiment. Even steady service had a **134.294 ms** pooled request p99. The separate promotion trial took **48.016 seconds** across 64 groups. Its pause p99 was **14.882 ms**, including a required wait for the old process to exit.

Use pauses to diagnose the handoff and request times to set deadlines. With 64 sockets per worker, promotion p99 exceeded 10 ms at 256 and 4,096 connections in both roles. See the [smaller groups](#choosing-a-worker-group-size) for the tradeoff at 256 connections.

The driver verified **11,418,592 replies across 68 completed trials** on the original loopback sockets. It saw no timeouts, missing replies, duplicates or reconnects. The 46 default trials accounted for 9,617,261 verified replies, including 9,331,292 in the measurement windows, across 30,226 connections opened in successive trials. The [smaller groups](#choosing-a-worker-group-size) accounted for the other 22 trials.

An earlier driver blocked on a read during promotion. The 8- and 256-connection attempts stopped incomplete. We changed the driver to yield on partial TLS reads and repeated the comparison from scratch.

### One connection in detail

In server promotion trial 2, A completed **786 replies** on the same socket during authentication. The pause through registration was **1.146 ms**. Times below share a start at A's preflight and come from consecutive boundaries for this one socket.

| Event | Elapsed ms | Who can serve |
| --- | ---: | --- |
| Control setup begins | 0.000 | A |
| Preflight completes | 49.257 | A |
| A parks the endpoint | 49.489 | Neither |
| A completes its commit signal | 49.654 | Neither |
| B is registered for dispatch | 50.636 | B |

B spent 0.801 ms waiting for source exit inside that pause. The first request answered by B took 1.236 ms from send to reply. A request can begin before parking or after it, and the peer still needs to read the reply after B resumes.

### Request latency

All timings below use **milliseconds**. Each role and action ran three times at 1 and 256 connections and once at 4,096. Timing columns use the median of the trial statistics for repeated runs. **Peak** is the largest individual sample across those trials. Reply counts are totals. The slow probes are separate.

**Pooled** columns use every measured request in a trial. **Worst/socket p99** takes the maximum per socket first, then finds the p99 across those maxima. **Previous** is that same worst/socket statistic in the [earlier trials](tls-trials.jsonl) with one-call preparation. That driver did not report a pooled p99. At one connection the worst/socket statistic is simply its longest wait.

| Sockets | Role | Action | Replies | Pooled p50 | Pooled p95 | Pooled p99 | Peak | Worst/socket p99 | Previous |
| ---: | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | server | Steady | 2,615 | 0.055 | 0.066 | 0.079 | 0.097 | 0.092 | 0.071 |
| 1 | server | Promote | 2,433 | 0.058 | 0.069 | 0.085 | 1.236 | 1.197 | 50.236 |
| 1 | server | Roll back | 2,455 | 0.058 | 0.066 | 0.084 | 0.248 | 0.227 | 47.125 |
| 1 | client | Steady | 2,765 | 0.055 | 0.064 | 0.075 | 0.090 | 0.089 | 0.155 |
| 1 | client | Promote | 2,480 | 0.058 | 0.071 | 0.082 | 1.476 | 1.238 | 47.962 |
| 1 | client | Roll back | 2,443 | 0.057 | 0.065 | 0.076 | 0.247 | 0.229 | 47.631 |
| 256 | server | Steady | 182,228 | 7.559 | 14.744 | 16.281 | 24.157 | 23.543 | 8.161 |
| 256 | server | Promote | 94,960 | 12.175 | 37.829 | 90.470 | 163.963 | 135.293 | 403.276 |
| 256 | server | Roll back | 99,061 | 10.609 | 34.812 | 72.822 | 196.092 | 126.499 | 386.864 |
| 256 | client | Steady | 182,160 | 7.806 | 15.433 | 17.169 | 24.923 | 24.319 | 18.021 |
| 256 | client | Promote | 97,882 | 11.755 | 33.693 | 87.659 | 169.855 | 164.394 | 399.959 |
| 256 | client | Roll back | 103,891 | 11.104 | 43.935 | 81.417 | 199.482 | 138.948 | 393.051 |
| 4,096 | server | Steady | 1,747,280 | 112.577 | 121.113 | 134.294 | 246.351 | 246.328 | 138.206 |
| 4,096 | server | Promote | 1,241,179 | 127.148 | 282.725 | 321.589 | 574.250 | 492.983 | 515.248 |
| 4,096 | server | Roll back | 1,234,338 | 126.273 | 285.261 | 325.184 | 575.292 | 509.999 | 2737.843 |
| 4,096 | client | Steady | 1,736,458 | 114.265 | 122.100 | 127.669 | 138.788 | 138.739 | 149.928 |
| 4,096 | client | Promote | 1,220,373 | 128.035 | 294.060 | 329.980 | 595.483 | 484.038 | 507.753 |
| 4,096 | client | Roll back | 1,213,105 | 128.487 | 294.893 | 328.788 | 569.630 | 532.089 | 2773.064 |

### Pause per socket

**Setup** is the median preflight. **Pause** starts only when A stops serving the selected socket. **Exit** is B's p99 wait for the old process. **Window** covers all sequential groups, including setup and the two replies required from each selected owner. These distributions have different populations and need not add up.

| Sockets | Role | Action | Setup p50 | Pause p50 | Pause p95 | Pause p99 | Peak pause | Exit p99 | Window |
| ---: | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | server | Promote | 49.257 | 1.109 | 1.109 | 1.109 | 1.146 | 0.772 | 51.088 |
| 1 | server | Roll back | 49.232 | 0.179 | 0.179 | 0.179 | 0.189 | — | 50.010 |
| 1 | client | Promote | 50.706 | 1.151 | 1.151 | 1.151 | 1.214 | 0.789 | 52.507 |
| 1 | client | Roll back | 49.163 | 0.181 | 0.181 | 0.181 | 0.192 | — | 49.950 |
| 256 | server | Promote | 10.145 | 9.276 | 13.645 | 14.318 | 15.142 | 13.076 | 1924.938 |
| 256 | server | Roll back | 10.050 | 0.400 | 1.483 | 2.709 | 3.865 | — | 1932.580 |
| 256 | client | Promote | 10.261 | 9.510 | 14.539 | 16.031 | 17.569 | 13.012 | 2003.243 |
| 256 | client | Roll back | 10.081 | 0.393 | 1.605 | 2.381 | 3.787 | — | 1929.754 |
| 4,096 | server | Promote | 13.845 | 8.998 | 13.168 | 14.882 | 17.906 | 12.223 | 48016.435 |
| 4,096 | server | Roll back | 13.906 | 0.395 | 1.273 | 2.086 | 3.397 | — | 48267.751 |
| 4,096 | client | Promote | 13.953 | 9.034 | 12.736 | 14.141 | 16.679 | 12.674 | 48442.696 |
| 4,096 | client | Roll back | 13.770 | 0.403 | 1.284 | 2.518 | 7.956 | — | 47928.867 |

At 4,096 connections, **1,411 inbound** and **1,417 outbound** sockets paused for at least 10 ms during promotion. Every rollback pause was under 10 ms. In all four runs, every socket's first post-decision request still took at least 10 ms. Only the aggregate trial rows are included here. To repeat this count with `--per-client`, group the records by role and action, then count `pause_ns` and `first_after_rtt_ns` values of at least 10,000,000 separately.

### Traffic during the transition

**Active** counts sockets with at least one reply observed during their own preflight, summed across trials. **Live replies** counts those replies. A socket can stay eligible to serve without completing a request during a short preflight. **First RTT** is the p99 of the first requests answered after the decision. **All waiting** includes scheduling on the peer. **Cleanup** is the p99 across retired processes.

| Sockets | Role | Action | Active / attempts | Live replies | First RTT | All waiting | Cleanup |
| ---: | --- | --- | ---: | ---: | ---: | ---: | ---: |
| 1 | server | Promote | 3 / 3 | 2,413 | 1.197 | 1.176 | 0.031 |
| 1 | server | Roll back | 3 / 3 | 2,435 | 0.227 | 0.208 | 1.101 |
| 1 | client | Promote | 3 / 3 | 2,460 | 1.238 | 1.220 | 0.032 |
| 1 | client | Roll back | 3 / 3 | 2,422 | 0.229 | 0.211 | 1.099 |
| 256 | server | Promote | 572 / 768 | 1,163 | 34.581 | 45.028 | 0.051 |
| 256 | server | Roll back | 561 / 768 | 1,135 | 17.052 | 23.035 | 0.321 |
| 256 | client | Promote | 602 / 768 | 1,209 | 35.297 | 25.283 | 0.306 |
| 256 | client | Roll back | 575 / 768 | 1,205 | 17.667 | 44.060 | 0.052 |
| 4,096 | server | Promote | 342 / 4,096 | 343 | 122.939 | 92.436 | 0.956 |
| 4,096 | server | Roll back | 323 / 4,096 | 323 | 286.973 | 68.975 | 1.299 |
| 4,096 | client | Promote | 325 / 4,096 | 326 | 231.734 | 106.109 | 1.119 |
| 4,096 | client | Roll back | 309 / 4,096 | 309 | 311.680 | 96.364 | 1.450 |

### One slow exchange

One of 64 connections in the first worker held its final request open for 250 ms at a total load of 256. In the [earlier promotion probe](https://github.com/eden-dev-inc/live-handoff/blob/bb5c842581e62a5b7a627bcf53df18ef728a7887/docs/tls-measurements.md#one-slow-exchange), 63 commits waited behind that request in both roles. Here the neighbors keep serving on A before promotion. During rollback, **Resumed** counts neighbors that answered again after their own rollback before the delayed request completed. **First reply** is the median time from the first group command to the neighbors' first post-decision replies. The p99 pause covers all sockets in the trial.

| Role | Action | Neighbor replies during delay | Resumed / 63 | Earlier commits | First reply | Pause p99 |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| server | Promote | 2,287 | 0 | 0 | 759.284 | 14.374 |
| server | Roll back | 2,330 | 63 | — | 498.207 | 3.095 |
| client | Promote | 2,268 | 0 | 0 | 755.090 | 13.701 |
| client | Roll back | 2,205 | 63 | — | 442.901 | 2.703 |

A slow request can delay the **decision** for a process without stopping service on its other sockets. After any irreversible commit the receiver still requires that process to exit. Size the group for the longest acceptable wait and plan how to handle an endpoint that cannot reach a boundary.

### Choosing a worker group size

At 256 connections we repeated the comparison with **16 sockets per worker**. This changes the number of source and successor pairs from 4 to 16. Fewer sockets share an exit, and the supervisor runs more groups in sequence.

For this workload, start with **16 sockets per worker** if the aim is to keep the p99 pause below 10 ms. All six promotion trials at that size met that target. The longest outbound promotion pause was 12.446 ms, so use a stricter check if every connection has a deadline. The inbound median promotion window grew from 1.925 s to 2.674 s. Pooled request p99 fell from 90.470 ms to 28.561 ms. The service and the peer still share the same two physical cores. Check the steady runs too, since their tails also changed.

Each cell compares **64 / 16 sockets per worker** in milliseconds. Values are medians of three trials. Both steady runs followed the corresponding promotion schedule. Slow probes are separate.

| Role | Action | Pause p99 | Pooled request p99 | Worst/socket p99 | Window |
| --- | --- | ---: | ---: | ---: | ---: |
| server | Steady | — | 16.281 / 13.095 | 23.543 / 21.052 | 1925.041 / 2674.460 |
| server | Promote | 14.318 / 5.614 | 90.470 / 28.561 | 135.293 / 47.524 | 1924.938 / 2674.236 |
| server | Roll back | 2.709 / 1.590 | 72.822 / 31.637 | 126.499 / 52.373 | 1932.580 / 2634.071 |
| client | Steady | — | 17.169 / 13.510 | 24.319 / 31.861 | 2003.297 / 2718.090 |
| client | Promote | 16.031 / 5.109 | 87.659 / 31.178 | 164.394 / 53.392 | 2003.243 / 2717.782 |
| client | Roll back | 2.381 / 1.162 | 81.417 / 35.081 | 138.948 / 57.115 | 1929.754 / 2699.565 |

The smaller-group run added **22 trials** including four slow probes. It covered 5,632 connections and 1,801,331 verified replies, with 1,745,100 in the measurement windows. It observed no timeouts, missing replies, duplicates or reconnects. To repeat it, use `--connections 256 --group-size 16 --trials 3` with a fresh output path.

We tested the smaller groups at 256 connections only. At 4,096 connections the same layout would require 256 process pairs, exceeding this test's task budget before starting any transfer threads.

### Inputs and data

The [JSON lines](tls-live-trials.jsonl) preserve each run from the [measured source](https://github.com/eden-dev-inc/live-handoff/commit/83cec5159b2d991fd4a39dba2dce2ee354a17710). Each metadata line identifies two freshly built applications. The first pair covers 1 and 256 connections, the second covers 4,096 and the third covers the smaller groups at 256. The [earlier method and results](https://github.com/eden-dev-inc/live-handoff/blob/bb5c842581e62a5b7a627bcf53df18ef728a7887/docs/tls-measurements.md) remain available alongside their [original dataset](tls-trials.jsonl).

Collected on 26 December 2026 on Linux 6.8 x86-64 with an AMD Ryzen 9 3950X. Each run used two reserved physical cores with four hardware threads, a four-CPU quota, a 4,800 MiB memory cap and a 256-task limit. Other jobs ran on separate cores. The driver used a descriptor limit of 1,024 in both repeated runs and 4,544 at scale. The external applications used Rust 1.93.0 release builds with rustix 1.1.7, aws-lc-rs 1.20.0 and fast-telemetry 0.11.0. The peer used Python 3.12.3 and OpenSSL 3.0.13.

The following SHA-256 digests identify the packages used to build the measured applications. We added the results, documentation and a packaged partial-reply regression test afterward. The library, example worker and measurement driver are unchanged.

| Archive | Bytes | SHA-256 |
| --- | ---: | --- |
| `live-handoff-0.5.0.crate` | 191,707 | `16af7d599a2c4199b18da73be712b6f3dd955a0cbe33bf0e28ceebb3f6b074cc` |
| `live-handoff-rustls-0.1.3.crate` | 408,500 | `8b85c6ff33dcf4eb042f4fbeac9ae73d561389ffb123e06e04979200f1f01c13` |

A single Python event loop drives all peers. There is at most one outstanding request per peer, so a stalled connection sends fewer requests and carries less weight in the pooled distribution. A delay can include the client, scheduling, network stack, application and handoff. Even the matched baseline includes these costs. The earlier comparison used a different dispatcher and a blocking peer reader. Differences between runs cannot be attributed to a single code change. One scale trial illustrates behavior on this host and provides no production guarantee. Repeat with your own connections, traffic shape and deadlines.

See [plain TCP measurements](latency.md#tcp-comparison-for-050) for the separate rollout and one-socket replacement experiments.
