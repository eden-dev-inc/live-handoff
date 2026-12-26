# Measure a TLS upgrade under traffic

A grant covers one endpoint. An inbound TLS server and an outbound TLS client follow the same ownership checks. The successor cannot serve until the source **process** has exited. A slow exchange on one connection can therefore delay other committed connections in that process. Connections on a different source can keep serving. This is separate from switching a [request handler](rollout.md) while the original host keeps the sockets.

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

The [driver](../scripts/measure-tls.py) keeps one request outstanding per connection. After a full mutually authenticated handshake and an initial application reply, the listener closes. Every client completes at least eight warmup round trips. Each eight-byte sequence must come back in order with the correct build marker. After the last reply a TLS close alert is required on every original socket. Wrong ownership, missing or repeated replies, timeout or closure fail the run. A partial run cannot establish zero errors.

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
- `worst_rtt_ns` takes the longest request round trip on each connection, then reports p50, p95, p99 and maximum across connections by nearest rank. `worst_spacing_ns` uses each connection's longest gap between replies. Client samples include the request already outstanding when measurement starts. The separate per-client file reports those four percentiles over each client's own round trips.
- `first_after_ns` measures time from each group's command to each member's first reply from the selected owner. `first_after_rtt_ns` measures only that request. `neighbors_first_after_ns` restricts the first clock to the first group's members other than its last one, the delayed connection in the slow probe. All three use the same nearest-rank percentiles. Baselines have no owner decision. The per-client file uses a zero-based enrollment index.
- `all_waiting_ns` is the longest interval from completion of the latest send until the next observed reply while every client has an unanswered request. `group_waiting_ns` restricts the calculation to the active group. Both include scheduling and the single Python event loop. A reply may already be queued in the kernel.
- `other_replies_first_group` counts replies from all other groups during the first wave. `commits_before_slow_reply` counts successful source commit signals observed before writing the delayed response. `exit_max_ns` is the largest receiver wait for source exit in the trial.
- Each `*_sum_ns` totals a [control step](telemetry.md#tls-worker-steps) over all endpoints. Several steps overlap across workers. Dividing by the connection count gives a mean per attempt for these successful trials. Adding phase sums would double-count work.
- `measured_replies` counts replies observed in the window. `verified_replies` also includes warmup traffic and final outstanding exchanges. It excludes the enrollment exchange. All checks must pass before a trial reports success.

The harness enables metrics and exports them locally at shutdown. It reconciles counts and expected error steps for each process. Logging stays off in the timing run. Use `bash scripts/verify-package.sh --tls` to check structured logs and queue pressure separately. Compare baseline and transfer under the same conditions. These measurements cannot predict a deadline on another host.
