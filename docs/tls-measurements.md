# TLS handoff under continuous traffic

The driver verified **60,490,286 replies** in 200 loopback trials. All arrived in order on the original connections. There were no timeouts, missing replies, duplicates or reconnects. The trials covered 143,360 connection instances with 256 or 4,096 open at once. We timed the 59,044,433 replies received during the measurement windows.

**Check the socket and request tails before choosing a rollout speed.** With 256 inbound connections and 16 sockets per worker, moving from one to two slots reduced the median promotion window from 2.991 to 2.234 seconds. The median p99 socket pause rose from 5.474 to 15.241 ms. On the outbound side it rose from 7.560 to 22.955 ms.

At 256 connections the driver's default of eight sockets per worker with one slot kept the p99 pause between 4.238 and 6.443 ms in six promotions across both roles. Four sockets per worker lowered the median request tails in both directions. One four-socket promotion had a pause p99 of 21.445 ms. Check the pauses and per-socket request tails together.

At 4,096 connections we compared 64 sockets per worker with the new default of 16. With one active group, p99 pause fell from 20.479 to 7.733 ms inbound and from 18.283 to 7.848 ms outbound. Inbound p99 across individual request tails fell from 494.561 to 330.344 ms. The inbound rollout took 135.959 seconds instead of 54.816. These are single trials.

Start with one active group for a tight pause budget. Use two if a held request must allow another group to finish. Test both roles under your own load. At 256 connections with eight sockets per worker, two slots gave a median promotion pause p99 of 14.465 ms inbound and 13.698 ms outbound. A smaller group alone cannot guarantee a single-digit pause.

[Results](#results) · [Slow requests](#one-slow-request) · [Trial data](#inputs-and-data) · [Reproduce the run](#reproduce-the-run) · [Timing fields](#interpret-the-samples)

## Results

Read each pair as **one active group / two active groups**. All times are in **milliseconds**. Both settings used the same binaries within each comparison. The server owns the inbound endpoint and the client owns the outbound endpoint. Promotion requires the source process to exit. Rollback here cancels before commit. For reversible handler selection on an existing socket, see [A/B routing](rollout.md).

At 256 connections we ran each ordinary scenario three times at every group size. Tables show the median of the three trial values in each column. **Max pause**, **Max p99** and **Min samples** give the extremes across those trials. At 4,096 connections each configuration ran once per setting and role. We use nearest rank for percentiles. Compare direction and workload within a row. Shared host load and run order can affect the results.

### Worker timing

**Setup** runs while the source can still serve. **Pause** starts when one socket leaves dispatch and ends when its selected owner registers it. **Window** runs from the first group command to the last group's second replies. It includes live setup. Overlapping durations cannot be added to get the window.

| Open | Per worker | Role | Action | Setup p99 | Pause p99 | Max pause | Window |
| ---: | ---: | --- | --- | ---: | ---: | ---: | ---: |
| 256 | 4 | server | promote | 85.509 / 121.674 | 5.056 / 10.821 | 24.856 / 13.600 | 6006.900 / 3984.051 |
| 256 | 4 | server | rollback | 92.052 / 122.690 | 1.983 / 3.867 | 4.304 / 10.363 | 6088.405 / 3866.722 |
| 256 | 4 | client | promote | 104.381 / 111.975 | 4.343 / 8.973 | 5.205 / 11.899 | 6083.996 / 3819.519 |
| 256 | 4 | client | rollback | 119.611 / 132.242 | 2.070 / 4.210 | 3.269 / 7.401 | 6228.303 / 3866.584 |
| 256 | 8 | server | promote | 104.213 / 139.342 | 4.580 / 14.465 | 5.336 / 19.084 | 3913.309 / 2764.939 |
| 256 | 8 | server | rollback | 94.955 / 147.865 | 1.747 / 3.979 | 4.616 / 9.371 | 3741.834 / 2775.592 |
| 256 | 8 | client | promote | 95.546 / 163.347 | 5.158 / 13.698 | 7.950 / 19.261 | 4001.489 / 2730.467 |
| 256 | 8 | client | rollback | 107.984 / 155.824 | 1.545 / 6.231 | 2.190 / 9.138 | 4004.273 / 2773.243 |
| 256 | 16 | server | promote | 118.744 / 193.350 | 5.474 / 15.241 | 7.104 / 63.723 | 2990.748 / 2233.513 |
| 256 | 16 | server | rollback | 145.829 / 197.629 | 1.589 / 3.874 | 2.399 / 17.058 | 2846.276 / 2221.501 |
| 256 | 16 | client | promote | 116.572 / 249.510 | 7.560 / 22.955 | 8.320 / 39.631 | 2947.746 / 2253.373 |
| 256 | 16 | client | rollback | 123.115 / 214.719 | 1.864 / 4.713 | 3.230 / 12.823 | 2985.983 / 2170.287 |
| 256 | 64 | server | promote | 215.408 / 373.944 | 16.714 / 25.698 | 18.472 / 29.378 | 1947.025 / 1666.406 |
| 256 | 64 | server | rollback | 208.512 / 439.766 | 2.377 / 4.408 | 4.963 / 7.713 | 1903.261 / 1672.697 |
| 256 | 64 | client | promote | 241.303 / 421.551 | 14.799 / 21.996 | 19.812 / 55.409 | 2089.128 / 1754.066 |
| 256 | 64 | client | rollback | 244.823 / 419.166 | 2.796 / 3.251 | 3.637 / 4.942 | 1995.025 / 1646.473 |
| 4,096 | 16 | server | promote | 122.578 / 189.530 | 7.733 / 22.773 | 10.201 / 43.729 | 135959.203 / 73501.607 |
| 4,096 | 16 | server | rollback | 128.155 / 196.352 | 1.896 / 3.277 | 5.046 / 9.310 | 137285.438 / 76025.478 |
| 4,096 | 16 | client | promote | 127.129 / 194.163 | 7.848 / 15.709 | 14.391 / 31.822 | 137730.432 / 75921.620 |
| 4,096 | 16 | client | rollback | 124.318 / 181.190 | 1.745 / 3.813 | 3.759 / 22.164 | 136080.275 / 73220.889 |
| 4,096 | 64 | server | promote | 249.515 / 368.890 | 20.479 / 25.638 | 26.585 / 88.200 | 54816.411 / 36099.281 |
| 4,096 | 64 | server | rollback | 220.166 / 367.218 | 2.492 / 4.753 | 5.334 / 112.019 | 52420.413 / 36208.506 |
| 4,096 | 64 | client | promote | 204.270 / 380.139 | 18.283 / 34.574 | 21.742 / 57.654 | 53306.542 / 36887.428 |
| 4,096 | 64 | client | rollback | 215.266 / 382.916 | 2.738 / 5.208 | 5.002 / 48.143 | 52063.400 / 35857.815 |

### During a promotion

Each column shows a separate per-socket p99. The decision clock starts when a socket leaves dispatch. The replacement must then observe the source exit and recheck authorization before activation. All three intervals occur inside the pause. The percentiles can come from different sockets and cannot be added. Other work during the pause includes reauthorization, flushing and scheduling.

| Open | Per worker | Role | Decision p99 | Wait for exit p99 | Activate p99 |
| ---: | ---: | --- | ---: | ---: | ---: |
| 256 | 4 | server | 0.924 / 3.858 | 3.942 / 9.959 | 0.029 / 0.021 |
| 256 | 4 | client | 1.372 / 3.296 | 3.551 / 6.452 | 0.017 / 0.022 |
| 256 | 8 | server | 0.977 / 4.719 | 3.825 / 13.350 | 0.017 / 0.021 |
| 256 | 8 | client | 1.576 / 3.193 | 4.676 / 12.674 | 0.016 / 0.042 |
| 256 | 16 | server | 0.944 / 3.851 | 4.461 / 12.734 | 0.015 / 0.036 |
| 256 | 16 | client | 0.787 / 4.114 | 5.975 / 11.487 | 0.015 / 0.016 |
| 256 | 64 | server | 1.288 / 3.697 | 13.852 / 22.808 | 0.015 / 0.017 |
| 256 | 64 | client | 1.383 / 2.820 | 13.317 / 18.819 | 0.014 / 0.016 |
| 4,096 | 16 | server | 1.398 / 2.685 | 5.812 / 12.217 | 0.018 / 0.014 |
| 4,096 | 16 | client | 1.491 / 2.921 | 6.585 / 12.289 | 0.017 / 0.017 |
| 4,096 | 64 | server | 2.107 / 2.975 | 17.495 / 23.280 | 0.021 / 0.014 |
| 4,096 | 64 | client | 2.022 / 4.463 | 16.583 / 32.718 | 0.013 / 0.014 |

In the inbound 4,096-connection trial at 64 sockets per worker, the exit wait p99 was 17.495 ms with one slot and 23.280 ms with two slots. The two-slot rollout finished in 36.099 seconds, with a pause p99 of 25.638 ms. The exit wait includes time until the receiving thread observes the exit. This experiment cannot separate work inside the source from contention for CPU.

### Client latency

**Each socket has equal weight.** We took the p99 of all measured round trips on each connection, then the p99 across those individual values. A busy connection cannot outweigh a less active one. **Steady** is the same calculation during matching baseline traffic. **Max p99** is the slowest individual connection's p99 during the action. **Min samples** gives the fewest replies measured on any one socket in the action or baseline. Below 100 samples, nearest-rank p99 is the maximum. Use a longer observation window before setting a budget from short trials.

| Open | Per worker | Role | Action | Steady | p99 across sockets | Max p99 | Min samples |
| ---: | ---: | --- | --- | ---: | ---: | ---: | ---: |
| 256 | 4 | server | promote | 17.906 / 18.819 | 25.866 / 43.441 | 26.796 / 49.789 | 566 / 268 |
| 256 | 4 | server | rollback | 17.906 / 18.819 | 25.070 / 43.300 | 25.977 / 46.720 | 592 / 272 |
| 256 | 4 | client | promote | 18.141 / 18.630 | 26.731 / 41.416 | 27.578 / 42.918 | 568 / 261 |
| 256 | 4 | client | rollback | 18.141 / 18.630 | 28.378 / 37.979 | 28.819 / 43.702 | 571 / 287 |
| 256 | 8 | server | promote | 17.953 / 19.035 | 29.137 / 50.651 | 33.064 / 58.870 | 310 / 155 |
| 256 | 8 | server | rollback | 17.953 / 19.035 | 33.058 / 58.255 | 36.054 / 62.654 | 312 / 165 |
| 256 | 8 | client | promote | 18.473 / 18.297 | 32.758 / 47.576 | 35.358 / 51.058 | 323 / 161 |
| 256 | 8 | client | rollback | 18.473 / 18.297 | 35.883 / 53.241 | 41.379 / 66.697 | 331 / 169 |
| 256 | 16 | server | promote | 18.259 / 22.760 | 36.627 / 71.674 | 39.767 / 89.531 | 209 / 108 |
| 256 | 16 | server | rollback | 18.259 / 22.760 | 38.864 / 100.574 | 50.058 / 116.186 | 209 / 96 |
| 256 | 16 | client | promote | 24.901 / 18.860 | 45.816 / 71.822 | 49.931 / 93.891 | 194 / 91 |
| 256 | 16 | client | rollback | 24.901 / 18.860 | 49.175 / 71.342 | 50.087 / 83.159 | 212 / 103 |
| 256 | 64 | server | promote | 23.110 / 23.798 | 114.614 / 281.392 | 148.495 / 313.410 | 111 / 48 |
| 256 | 64 | server | rollback | 23.110 / 23.798 | 104.794 / 177.796 | 126.609 / 314.765 | 98 / 45 |
| 256 | 64 | client | promote | 23.016 / 22.711 | 103.987 / 259.363 | 108.000 / 338.893 | 99 / 56 |
| 256 | 64 | client | rollback | 23.016 / 22.711 | 106.149 / 195.580 | 121.732 / 258.903 | 104 / 49 |
| 4,096 | 16 | server | promote | 302.202 / 179.274 | 330.344 / 375.778 | 339.023 / 384.570 | 815 / 409 |
| 4,096 | 16 | server | rollback | 302.202 / 179.274 | 334.944 / 373.016 | 347.298 / 382.584 | 806 / 418 |
| 4,096 | 16 | client | promote | 336.272 / 163.743 | 334.291 / 379.511 | 373.010 / 389.376 | 793 / 401 |
| 4,096 | 16 | client | rollback | 336.272 / 163.743 | 334.969 / 382.322 | 351.332 / 433.995 | 811 / 395 |
| 4,096 | 64 | server | promote | 310.122 / 174.554 | 494.561 / 755.091 | 521.036 / 759.876 | 292 / 138 |
| 4,096 | 64 | server | rollback | 310.122 / 174.554 | 483.160 / 644.867 | 504.006 / 711.510 | 272 / 143 |
| 4,096 | 64 | client | promote | 299.442 / 265.164 | 455.305 / 747.851 | 508.846 / 758.301 | 276 / 134 |
| 4,096 | 64 | client | rollback | 299.442 / 265.164 | 479.950 / 817.222 | 489.924 / 817.518 | 270 / 138 |

### Pooled requests and worst cases

**Steady p99** covers requests without a transfer. Its traffic window follows the promotion's group durations. We use the same baseline for rollback. **RTT p99** pools requests during the action. **Worst/socket p99** uses the longest round trip on each socket, giving each connection equal weight. **All waiting** is the longest gap between replies while every client has an outstanding request.

| Open | Per worker | Role | Action | Steady p99 | RTT p99 | Worst/socket p99 | All waiting |
| ---: | ---: | --- | --- | ---: | ---: | ---: | ---: |
| 256 | 4 | server | promote | 9.887 / 10.761 | 21.527 / 33.850 | 37.115 / 58.706 | 6.152 / 9.627 |
| 256 | 4 | server | rollback | 9.887 / 10.761 | 21.345 / 33.659 | 37.782 / 63.271 | 6.284 / 9.791 |
| 256 | 4 | client | promote | 9.915 / 16.259 | 21.372 / 32.393 | 38.859 / 58.646 | 6.129 / 11.841 |
| 256 | 4 | client | rollback | 9.915 / 16.259 | 23.607 / 30.419 | 39.215 / 52.427 | 9.080 / 8.048 |
| 256 | 8 | server | promote | 16.754 / 17.786 | 24.355 / 40.793 | 41.219 / 76.762 | 6.055 / 10.069 |
| 256 | 8 | server | rollback | 16.754 / 17.786 | 25.556 / 38.953 | 42.194 / 72.185 | 7.041 / 10.264 |
| 256 | 8 | client | promote | 17.242 / 17.091 | 26.810 / 38.405 | 43.338 / 54.936 | 4.660 / 13.073 |
| 256 | 8 | client | rollback | 17.242 / 17.091 | 31.124 / 39.797 | 52.693 / 76.582 | 14.448 / 16.189 |
| 256 | 16 | server | promote | 16.812 / 17.636 | 29.807 / 58.401 | 54.082 / 99.988 | 12.193 / 26.346 |
| 256 | 16 | server | rollback | 16.812 / 17.636 | 31.985 / 79.647 | 56.781 / 111.860 | 12.065 / 19.048 |
| 256 | 16 | client | promote | 17.597 / 17.363 | 39.821 / 63.117 | 66.043 / 101.901 | 12.339 / 24.334 |
| 256 | 16 | client | rollback | 17.597 / 17.363 | 38.376 / 61.651 | 70.866 / 95.282 | 18.061 / 19.429 |
| 256 | 64 | server | promote | 17.120 / 17.528 | 110.674 / 190.122 | 163.923 / 281.392 | 36.301 / 71.052 |
| 256 | 64 | server | rollback | 17.120 / 17.528 | 80.605 / 168.843 | 126.684 / 177.796 | 62.094 / 46.263 |
| 256 | 64 | client | promote | 17.598 / 17.752 | 84.924 / 200.427 | 141.664 / 259.363 | 22.456 / 38.597 |
| 256 | 64 | client | rollback | 17.598 / 17.752 | 77.284 / 151.059 | 159.856 / 195.580 | 40.234 / 75.150 |
| 4,096 | 16 | server | promote | 173.149 / 167.214 | 210.855 / 284.324 | 442.660 / 467.555 | 37.059 / 36.288 |
| 4,096 | 16 | server | rollback | 173.149 / 167.214 | 220.894 / 297.794 | 408.493 / 476.076 | 35.463 / 93.595 |
| 4,096 | 16 | client | promote | 305.058 / 160.973 | 234.746 / 287.912 | 415.614 / 477.137 | 66.526 / 90.568 |
| 4,096 | 16 | client | rollback | 305.058 / 160.973 | 213.402 / 286.693 | 382.144 / 465.872 | 36.729 / 81.092 |
| 4,096 | 64 | server | promote | 163.336 / 167.860 | 420.854 / 547.002 | 606.902 / 777.883 | 115.063 / 215.567 |
| 4,096 | 64 | server | rollback | 163.336 / 167.860 | 355.216 / 564.909 | 567.695 / 794.294 | 80.857 / 106.050 |
| 4,096 | 64 | client | promote | 160.562 / 161.707 | 355.001 / 573.005 | 557.832 / 781.777 | 105.570 / 235.991 |
| 4,096 | 64 | client | rollback | 160.562 / 161.707 | 346.797 / 598.702 | 518.012 / 836.182 | 76.183 / 199.897 |

Use client observations to set deadlines. One Python event loop drove every peer with one request outstanding per connection. A slow peer contributed fewer samples to pooled RTT. CPU scheduling and time spent servicing other peers can delay observation of bytes already in the kernel. See [how to measure your own service](latency.md#measure-your-own-service).

### One slow request

At 256 connections the source held a request for at least 250 ms. The first group kept serving its other sockets. During promotion (`slow`) no neighbor in that process committed before the held reply. During `slow-rollback`, neighbors could resume individually. **Resumed** counts distinct neighbors that answered after cancellation during the delay. Each probe ran once per setting. The full-trial p99 can miss a single slow request.

| Per worker | Role | Probe | Neighbor replies during delay | Resumed | Pause p99 | RTT p99 |
| ---: | --- | --- | ---: | ---: | ---: | ---: |
| 4 | server | slow | 84 / 72 | 0 / 0 | 4.316 / 10.553 | 20.592 / 30.874 |
| 4 | server | slow-rollback | 87 / 78 | 3 / 3 | 2.225 / 5.679 | 20.115 / 30.100 |
| 4 | client | slow | 72 / 69 | 0 / 0 | 4.224 / 10.649 | 22.004 / 26.562 |
| 4 | client | slow-rollback | 78 / 69 | 3 / 3 | 2.533 / 9.579 | 20.840 / 33.087 |
| 8 | server | slow | 203 / 161 | 0 / 0 | 3.654 / 14.443 | 26.221 / 37.679 |
| 8 | server | slow-rollback | 203 / 154 | 7 / 7 | 1.345 / 6.079 | 26.096 / 42.769 |
| 8 | client | slow | 189 / 154 | 0 / 0 | 5.867 / 15.714 | 29.714 / 35.162 |
| 8 | client | slow-rollback | 196 / 169 | 7 / 7 | 1.890 / 5.386 | 28.449 / 37.755 |
| 16 | server | slow | 435 / 315 | 0 / 0 | 5.318 / 29.152 | 38.586 / 72.769 |
| 16 | server | slow-rollback | 420 / 315 | 15 / 15 | 2.040 / 7.280 | 33.101 / 75.138 |
| 16 | client | slow | 420 / 315 | 0 / 0 | 11.528 / 22.601 | 36.860 / 61.207 |
| 16 | client | slow-rollback | 421 / 270 | 15 / 15 | 2.511 / 3.680 | 44.163 / 62.246 |
| 64 | server | slow | 2,154 / 1,567 | 0 / 0 | 13.497 / 18.529 | 107.876 / 144.591 |
| 64 | server | slow-rollback | 2,262 / 868 | 63 / 63 | 3.427 / 2.341 | 85.848 / 192.183 |
| 64 | client | slow | 2,120 / 1,093 | 0 / 0 | 22.865 / 81.699 | 125.097 / 109.454 |
| 64 | client | slow-rollback | 2,268 / 558 | 63 / 63 | 3.286 / 5.358 | 115.771 / 183.687 |

A count of replies cannot show which other groups completed. The [independent progress check](groups.md#exercise-independent-workers) holds a request until other groups have actually promoted and answered on their new workers. We keep those synchronized tests separate from the timings above.

## Inputs and data

We ran these trials on 28 December 2026 on Linux x86-64 loopback with the [0.7.0-rc.1 worker source](https://github.com/eden-dev-inc/live-handoff/commit/ea18028b6bd151add8e106432cdf47bf7c9754c5). The measured archive had 650,130 bytes and SHA-256 `5654d34a21ca280f73e78c5e784dda81065aeb0cf3c24fcd76cf3d03b2462171`. We used two optimized builds of that library per connection count. The [measurement driver](../scripts/measure-tls.py) added per-connection p99 reporting and ran the same workers first with one slot and then with two. Its measured SHA-256 was `e9b579026e8ae039c8feaaea107e2b972e4ad3280c04b8f2c268905f1d436db4`. We kept the worker and library code fixed. These measurements do not establish compatibility across library releases.

Each job used two physical cores (four hardware threads) on an AMD Ryzen 9 3950X. The table gives the allowed memory in MiB and task limit for the whole job. Workers used Rust 1.93.0 with TLS and telemetry enabled and logging disabled. The peer used Python 3.12.3 and OpenSSL 3.0.13. Each file contains a metadata line followed by all trial records for each limit. The two metadata lines identify the same worker digests. We checked the distributions of socket pauses, request p99s and maxima against the individual measurements before discarding the private client records.

| Per worker | Open | Trials | Verified replies | MiB | Tasks | Data | SHA-256 |
| ---: | --- | ---: | ---: | ---: | ---: | --- | --- |
| 4 | 256 | 44 | 5,790,737 | 2,300 | 256 | [JSONL](tls-4-per-worker.jsonl) | `159a4a40472eaa2ceedb0702703831f24842ea8d9abc7f0541bbf6675eace77f` |
| 8 | 256 | 44 | 3,685,807 | 2,300 | 256 | [JSONL](tls-8-per-worker.jsonl) | `1831458af23f0b5d85e6a252e9b2e0d68a88dae6c5a88b3b142864341edc2bd8` |
| 16 | 256 | 44 | 2,578,460 | 2,300 | 256 | [JSONL](tls-16-per-worker.jsonl) | `738121444a830ad756cfbbae22fb98fbc6d3e2c2f2e588821f7fb7b1d466563e` |
| 64 | 256 | 44 | 1,628,441 | 2,300 | 256 | [JSONL](tls-64-per-worker.jsonl) | `2b9ed2107694ea91c4584b6c9e581b6a57f557aad3fb5095ced1131eab0f3885` |
| 16 | 4,096 | 12 | 33,663,565 | 3,350 | 768 | [JSONL](tls-4096-16-per-worker.jsonl) | `d9f702eb5b8c4c559a3b525932e6c3f840ebeb496656d51132d0fda08cfe7c25` |
| 64 | 4,096 | 12 | 13,143,276 | 3,350 | 768 | [JSONL](tls-4096-64-per-worker.jsonl) | `5e0fb2bf72f1e952f32d87500083b60b8fdc93e0238ddb9270530ff6ad0c3da3` |

## Reproduce the run

Use Linux x86-64, the [TLS example prerequisites](tls.md#try-both-roles) and a clean checkout. Check process, memory and descriptor limits before the larger cases. Each invocation builds two workers, uses the same binaries for both limits and enrolls fresh connections for every trial. The published comparison used the same binary pair across group sizes at each load. The commands below rebuild for each group size.

```bash
set -euo pipefail
run=$(mktemp -d)
export CARGO_TARGET_DIR="$run/target"

compare_groups() {
    local size=$1 trials=$2
    shift 2
    local prefix="$run/$size-$1"
    bash scripts/verify-package.sh --tls-latency --connections "$@" --group-size "$size" \
        --max-active 1 2 --trials "$trials" --per-client "$prefix-clients.jsonl" | tee "$prefix.log"
}

compare_groups 4 3 256
compare_groups 8 3 256
compare_groups 16 3 256
compare_groups 64 3 256
compare_groups 16 1 4096
compare_groups 64 1 4096
```

The log lines beginning with `{` contain metadata and trial summaries. The files above use compact JSON. Keep per-client data private. Match a client record by `max_active`, connection count, role, mode, trial and index. Use a fresh directory for each experiment. To rehearse on a smaller machine, try `compare_groups 4 1 1 12`. To measure a single limit, use `--max-active 1` or `--max-active 2`.

The [driver](../scripts/measure-tls.py) keeps one request outstanding per connection. After a full mutually authenticated handshake and an initial application reply, the listener closes. Every client completes at least eight warmup round trips. Each eight-byte sequence must come back in order with the correct build marker. After the last reply a TLS close alert is required on every original socket. Wrong ownership, missing or repeated replies, timeout or closure fail the run. The driver stops on the first failure and writes an incomplete row. A selector timeout counts every stalled peer seen at that check. A worker or control channel timeout does not establish a client count. A skipped or repeated sequence records the first detected violation. Omitted counts are unknown.

## What the workers do

The [example worker](../examples/common/tls_load.rs) uses small groups by default. The driver chooses eight sockets per process, increasing this to keep the largest requested workload within 256 process pairs. This gives 16 per process at 4,096 connections. Use `--group-size` to override it. The application chooses its own group sizes. Two builds run for each group. Before timing they load their configuration, connect private control sockets and complete application TLS enrollment. When the supervisor sends grants, up to four lanes on A run `preflight` while the dispatcher keeps answering the same connections. Each receiver on B waits in its own thread. A keeps its neighbors live until the group's controls are warm.

In a transitioning group the dispatcher polls for readable owners between control messages. A free transfer lane asks for one owner at a time. At a completed request boundary A removes that owner from dispatch, captures fresh state and waits for B's readiness. An activated or recovered owner can rejoin service as soon as its own decision allows it. Stable groups use round-robin service. This echo workload has one complete, fixed-size request in flight on every connection. Use a bounded, nonblocking application parser for peers that can send incomplete frames or go idle.

| Run | Action |
| --- | --- |
| `promote` | A commits each prepared socket and exits after its last commit. Each B checks exit and authorization, activates, flushes and registers its own socket. |
| `baseline` | A keeps serving. The driver follows each preceding promotion wave's duration and advances on the next reply. |
| `rollback` | A cancels each offer and immediately registers the returned owner. B sees a closed channel while awaiting commit and never serves. |
| `slow` | Hold one final application request open for 250 ms. A keeps serving its neighbors until that request finishes, then promotes the group. |
| `slow-rollback` | Apply the same delay but let the other connections roll back and resume independently during it. |

The two slow probes run once per role at 256 connections on the last member of the first group. The remaining groups run the corresponding ordinary action. The default is one active group. Use [the supervisor example](groups.md) with `--max-active 2` to overlap independent groups. Each slot becomes reusable after **two** post-decision replies on every socket in that group. Add `--check-groups` for the synchronized `held` and `held-rollback` probes. The [functional ownership test](tls.md#try-both-roles) separately holds A alive for 50 ms after commit. The timing driver has no such hold.

At 4,096 connections a group size of 64 requires 64 process pairs. A group size of 16 requires 256 pairs. Allow up to one receiver thread per socket and four source lanes in each active group, plus the scheduler, driver and launch tools. The driver needs a descriptor limit of at least 4,544 or 5,696 respectively and can raise its soft limit only to its existing hard limit. Smaller groups reduce the shared exit dependency and require more processes.

## Interpret the samples

Schema 4 starts each limit's run with both executable digests, peer versions, CPU and descriptor limits and warmup count. Each trial records the configured `max_active` and the observed `peak_active`. For the baseline, this peak counts concurrent timers while no worker transfers. All fields ending in `_ns` use nanoseconds. The four entries of each distribution are **p50, p95, p99 and maximum** by nearest rank. Keep the following clocks separate.

| Field | Population and interval |
| --- | --- |
| `rtt_ns` | Every measured request pooled across clients, from the start of its send to receipt of the complete reply. Only replies arriving in the window count, including requests already in flight at its start. |
| `socket_p99_ns` | p50, p95, p99 and maximum across connections' individual request p99s. Index 2 is the equal-weight p99 across sockets. |
| `min_samples_per_socket` | Smallest number of measured replies on any connection. |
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
