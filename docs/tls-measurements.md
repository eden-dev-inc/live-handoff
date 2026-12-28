# TLS handoff under continuous traffic

In 38 loopback trials of Live Handoff 0.6.0, the driver verified **10,198,213 replies** on the original connections. It observed no timeouts, missing replies, duplicates or reconnects. The trials covered 32,768 connection instances, with 256 or 4,096 open at once. The timing windows contained 9,889,246 replies.

**Worker size mattered.** At 256 connections, all six ordinary promotions with 16 sockets per worker kept the socket pause p99 below 10 ms. With 64 per worker, both directions exceeded 10 ms at both loads. Smaller groups took longer to finish the full rollout at 256. We did not test 16 per worker at 4,096.

[Results](#results) · [Slow requests](#one-slow-request) · [Trial data](#inputs-and-data) · [Reproduce the run](#reproduce-the-run) · [Timing fields](#interpret-the-samples)

## Results

**Server** means the worker owns the inbound TLS endpoint. **Client** means it owns the outbound endpoint. Each worker group moves in turn. A is the source and B is the replacement. In a promotion, the new owner must wait for A to exit. A rollback here cancels a prepared transfer before commit. For reversible handler selection on a socket that stays on A, see [A/B routing](rollout.md).

All times in the tables are **milliseconds**. For 16 sockets per worker, each ordinary scenario ran three times. We report the median of the three trial values for each column, except **Max pause**, which is the longest individual pause across all three. For 64 sockets per worker, each scenario ran once. The [slow probes](#one-slow-request) are separate. Percentiles use nearest rank within each trial.

### Worker timing

**Setup** covers authentication while A can still serve. **Pause** starts when A stops dispatching that socket and ends when its selected owner registers it. **Window** covers all groups from the first command through the last group's replies, including live setup. These intervals overlap.

| Open | Per worker | Role | Action | Setup p99 | Pause p99 | Max pause | Window |
| ---: | ---: | --- | --- | ---: | ---: | ---: | ---: |
| 256 | 16 | server | promote | 105.151 | 4.909 | 5.412 | 2603.170 |
| 256 | 16 | server | rollback | 106.650 | 1.261 | 2.260 | 2575.897 |
| 256 | 16 | client | promote | 106.816 | 4.483 | 6.779 | 2613.926 |
| 256 | 16 | client | rollback | 115.018 | 1.028 | 1.492 | 2601.135 |
| 256 | 64 | server | promote | 215.043 | 15.399 | 15.983 | 1994.580 |
| 256 | 64 | server | rollback | 209.570 | 1.908 | 2.410 | 1894.888 |
| 256 | 64 | client | promote | 228.399 | 17.175 | 17.500 | 1991.934 |
| 256 | 64 | client | rollback | 201.617 | 2.584 | 3.429 | 1792.281 |
| 4,096 | 64 | server | promote | 215.257 | 16.947 | 20.727 | 52676.455 |
| 4,096 | 64 | server | rollback | 220.365 | 2.444 | 6.250 | 52639.912 |
| 4,096 | 64 | client | promote | 214.512 | 18.660 | 24.436 | 53008.130 |
| 4,096 | 64 | client | rollback | 214.905 | 2.888 | 6.331 | 52882.823 |

For example, 4,096 inbound connections required 64 groups. The traffic window lasted **52.676 seconds**. Each connection had its own pause. The longest individual pause was **20.727 ms**.

### Client latency

**Steady p99** measures requests with no transfer, matching the duration of each promotion wave. We use that same baseline for rollback. **RTT p99** pools the requests during the action. **Worst/socket p99** uses just the longest round trip on each socket. **All waiting** is the longest interval with an outstanding request on every connection and no reply observed by the driver.

| Open | Per worker | Role | Action | Steady p99 | RTT p99 | Worst/socket p99 | All waiting |
| ---: | ---: | --- | --- | ---: | ---: | ---: | ---: |
| 256 | 16 | server | promote | 8.067 | 31.722 | 51.827 | 15.051 |
| 256 | 16 | server | rollback | 8.067 | 29.043 | 44.897 | 12.035 |
| 256 | 16 | client | promote | 12.530 | 31.608 | 65.099 | 12.740 |
| 256 | 16 | client | rollback | 12.530 | 26.856 | 52.487 | 12.028 |
| 256 | 64 | server | promote | 16.228 | 122.486 | 168.451 | 92.093 |
| 256 | 64 | server | rollback | 16.228 | 72.520 | 118.370 | 30.053 |
| 256 | 64 | client | promote | 17.054 | 76.366 | 112.629 | 51.234 |
| 256 | 64 | client | rollback | 17.054 | 133.807 | 170.938 | 43.192 |
| 4,096 | 64 | server | promote | 170.630 | 357.292 | 645.941 | 95.925 |
| 4,096 | 64 | server | rollback | 170.630 | 359.407 | 530.190 | 86.934 |
| 4,096 | 64 | client | promote | 170.419 | 357.382 | 569.325 | 96.060 |
| 4,096 | 64 | client | rollback | 170.419 | 362.593 | 596.490 | 69.634 |

Use request times to set client deadlines. At 4,096 inbound connections even the steady request p99 reached **170.630 ms**. A single Python event loop drove all peers, with one request outstanding per connection. Slower peers contributed fewer requests to the pooled distribution. Scheduling and contention can delay observations, even when a reply is already in the kernel. See [how to measure your own service](latency.md#measure-your-own-service).

### One slow request

At 256 open connections, the source held one request in the first group for at least 250 ms. During promotion (`slow`), A continued answering its neighbors. **No neighbor committed before the delayed reply.** During `slow-rollback`, every neighbor resumed on A and answered at least once before the delayed reply. Each row represents one probe. The two p99 columns cover the full trial, so a single delayed request can fall outside either percentile.

| Per worker | Role | Probe | Neighbor replies during delay | Resumed during delay | Pause p99 | RTT p99 |
| ---: | --- | --- | ---: | ---: | ---: | ---: |
| 16 | server | slow | 600 | 0 / 15 | 6.208 | 29.191 |
| 16 | server | slow-rollback | 608 | 15 / 15 | 2.249 | 27.424 |
| 16 | client | slow | 555 | 0 / 15 | 4.239 | 26.396 |
| 16 | client | slow-rollback | 585 | 15 / 15 | 0.885 | 24.742 |
| 64 | server | slow | 2,340 | 0 / 63 | 13.748 | 72.634 |
| 64 | server | slow-rollback | 2,152 | 63 / 63 | 3.391 | 82.094 |
| 64 | client | slow | 2,203 | 0 / 63 | 14.834 | 96.385 |
| 64 | client | slow-rollback | 2,016 | 63 / 63 | 3.425 | 111.647 |

Use [live preparation](tls.md#authenticate-while-serving) to keep serving while a replacement starts. Smaller groups limit how many sockets share a worker's exit. The recorded runs advanced one group at a time, so a delay in the first group also postpones the next group's start.

## Inputs and data

On 27 December 2026 we ran two sets of trials on Linux x86-64 loopback. Each set used a fresh pair of release builds of the same [0.6.0 source](https://github.com/eden-dev-inc/live-handoff/commit/24b8a0f27bfe6c4a0e68cc4dcf639035680a501b). The measured package was 618,554 bytes with SHA-256 `37ae9ad13e76fd1497bd19eb2d5413d89f72f79e9a1d598ef5ff6cbf19ec8dba`. That digest identifies the archive **before** these results and the documentation check were added. Later revisions changed the worker decision code. These observations describe that measured build. Repeat the trials with your own pair before setting a latency budget.

Each run had two physical cores (four hardware threads) on an AMD Ryzen 9 3950X and a 4,800 MiB memory limit. Workers used Rust 1.93.0 with TLS and telemetry enabled and logging disabled. The peer used Python 3.12.3 and OpenSSL 3.0.13. The following JSON Lines files contain one metadata record with both executable digests followed by every trial in that set.

| Per worker | Open | Trials | Verified replies | Data | SHA-256 |
| ---: | --- | ---: | ---: | --- | --- |
| 16 | 256 | 22 | 1,811,236 | [16 per worker](tls-16-per-worker.jsonl) | `bdb1ac84c26b12f318a72c2f10aaf0dac3c05427d532a784f7e72cbfe2dd39e4` |
| 64 | 256 and 4,096 | 16 | 8,386,977 | [64 per worker](tls-64-per-worker.jsonl) | `c483ab1838d0096c115294ca376143e088229e86873681b8f59d7c198f3b48eb` |

## Reproduce the run

Use Linux x86-64, the [TLS example prerequisites](tls.md#try-both-roles) and a clean checkout. The launcher builds two applications against the unpacked crate and creates local test identities. It uses loopback only. Check CPU, memory, file descriptor and task limits before running the larger case.

```bash
set -euo pipefail
run=$(mktemp -d)
export CARGO_TARGET_DIR="$run/target"

bash scripts/verify-package.sh --tls-latency --connections 256 --group-size 16 --trials 3 \
  --per-client "$run/clients.jsonl" | tee "$run/results.log"
bash scripts/verify-package.sh --tls-latency --connections 256 4096 --group-size 64 --trials 1 \
  --per-client "$run/scale-clients.jsonl" | tee "$run/scale.log"
```

The lines starting with `{` in each log contain the run metadata and trial summaries. The checked-in files use compact JSON. Keep individual client records private. Use a new output directory for each experiment. To rehearse on a smaller machine, use `--connections 1 8 --group-size 4 --trials 1`. Select a single direction with `--roles server` or `--roles client`.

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

The two slow probes run once per role at 256 connections on the last member of the first group. The remaining groups run the corresponding ordinary action. The default is one active group. Use [the supervisor example](groups.md) with `--max-active 2` to overlap independent groups. Each slot becomes reusable after **two** post-decision replies on every socket in that group. Add `--check-groups` for the synchronized `held` and `held-rollback` probes. The [functional ownership test](tls.md#try-both-roles) separately holds A alive for 50 ms after commit. The timing driver has no such hold.

At 4,096 connections and group size 64, allow for 64 pairs of processes, up to 64 receiver threads and four source lanes per active group, plus the scheduler, driver and launch tools. The driver needs over 4,500 file descriptors and can raise its soft limit up to its existing hard limit. A smaller group reduces the shared exit dependency and requires more processes.

## Interpret the samples

The driver emits JSON lines. Schema 3 adds `max_active` and the observed `peak_active` to the original schema 2 timing records. Both schemas start each run with both executable digests, peer versions, CPU and descriptor limits and warmup count. All fields ending in `_ns` use nanoseconds. The four entries of each distribution are **p50, p95, p99 and maximum** by nearest rank. Keep the following clocks separate.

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
| `wave_ns`, `window_ns` | Group durations in roster order (which can overlap), and the entire observation window from the first command through the final group's second replies. Both include live preparation. |

The driver and both workers use the same Linux `CLOCK_MONOTONIC` in one time namespace for cross-process intervals. The supervisor pairs events by enrollment order. It rejects missing, inverted or double-owner timelines. A worker reports its own [control steps](telemetry.md#tls-worker-steps) with a local monotonic timer. `*_sum_ns` sums one step across a trial. The steps overlap. Do not add the sums or subtract setup from a client's wait.

- `all_waiting_ns` is the longest interval from completion of the latest send until the next observed reply with every client waiting. `group_waiting_ns` restricts it to the active group. Both include scheduling and the single Python event loop. A reply may already be queued in the kernel.
- `other_replies_first_group` counts replies from other groups in the first wave. During a slow request, `sibling_replies_during_slow` counts neighboring replies on the same source and `resumed_siblings_during_slow` counts distinct neighbors that already answered after rollback. `commits_before_slow_reply` counts earlier commits on that source.
- `read_waits` counts nonblocking reads that needed more socket activity before the full application reply was available, including warmups and final outstanding replies. TLS control traffic alone can wake a reader. The driver keeps the partial frame and original send timestamp while serving other peers. The [partial-reply test](../tests/tls_traffic.py) withholds a reply fragment until another peer progresses and checks that the original timer survives. It never resends an application request. A blocked or failed send aborts the run.
- `verified_replies` includes warmups and final outstanding exchanges but excludes enrollment. `measured_replies` counts only replies observed in the window. The optional per-client file gives each socket's sample count, own RTT distribution and individual timing observations. A baseline has no pause or decision.

Metrics stay enabled. Workers export at shutdown. The exiting source's reporting cost counts toward the wait for exit. After the window the supervisor returns the measured outcomes to the surviving worker and reconciles counts, expected errors, pause sums and cleanup against its export. Logging stays off in these runs. Run `bash scripts/verify-package.sh --tls` for structured logs and queue pressure.
