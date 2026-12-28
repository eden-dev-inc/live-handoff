# Keep a warm counter on the original connection

Use the optional `shardmap` feature when a request on the transferred connection needs retained cache state. The [counter service](../examples/cache.rs) sends one increment and waits for one acknowledgement. After A exits, the same client asks B for the result on the same socket. B must find 41 with the original expiration time. Its own `Arc<AtomicU64>` starts at zero.

## Try the counter from source

From the [source checkout](../README.md#try-it-locally), run the example with the cache feature. Cargo downloads ShardMap 0.12.1 from crates.io.

```sh
cargo run --locked --features shardmap --example cache -- handoff
```

## Use the counter in a separate application

Start in the parent directory of a clean `live-handoff/` checkout on Linux x86-64. Choose a location where `demo/` does not exist. This example copies the host code from the [release checkout](../README.md#try-it-locally). Cargo downloads the library and ShardMap from crates.io.

```sh
(
set -eu
mkdir demo
cd demo
mkdir -p src/common
cp ../live-handoff/examples/cache.rs src/main.rs
cp ../live-handoff/examples/common/host.rs src/common/
cat >Cargo.toml <<'TOML'
[package]
name = "visits"
version = "1.0.0"
edition = "2024"

[workspace]

[features]
telemetry = ["live-handoff/telemetry"]
logging = ["telemetry", "live-handoff/logging"]

[dependencies]
live-handoff = { version = "=0.7.0-rc.1", features = ["shardmap"] }
TOML
cargo run -- handoff
cargo run --locked -- interrupt
cargo run --locked -- abort
cargo run --locked -- refuse
cargo run --locked --features telemetry -- interrupt
cargo run --locked --features logging -- abandon
)
```

Record the example's Git revision, commit the application's lockfile and qualify the exact pair of executables. To compare two builds now, pass the absolute path to the second trusted binary after the mode. The package verifier does this for each of the five cases.

| Mode | What the client observes | Decision |
| --- | --- | --- |
| `handoff` | B reads 41 on the original connection. The original deadline matches. | COMMIT |
| `interrupt` | GET waits while B holds the pending activation. It completes once B activates the cache and TCP together. | COMMIT |
| `abandon` | After the one ADD reply, B drops the committed participant. The client observes EOF. A remains fenced and B records [LH150](logging.md). | COMMIT |
| `abort` | A continues with 41 in both the cache and its original local counter. | ABORT |
| `refuse` | B requires a different cache limit and declines. The original A still serves both values. | ABORT |

When the service resumes, the check compares the server socket identity, the value, the absolute expiry and the local initializer. It also checks for a second reply before EOF. It never retries ADD. A real application must make its own arrangements for durable effects and ambiguous writes.

## Integrate the two entry points

1. **Choose a compatible pair.** Use one supported Linux host, a trusted launcher and two approved binaries. Match the ShardMap engine build, compiler and layout, including the fixed virtual address range. Agree on a nonzero application profile binding the safe point, namespaces, key and value codecs and schema. Use an independent `cache::Profile` on B to check the exact Format 5 limits and memory policy. The example uses pageable memory. See [memory limits](memory.md).
2. **Prepare both processes.** Call `cache::protect_current_process()` after final credential changes and before acquiring native backing in each process. Keep it in effect throughout the lifetime of the mapping. Plan for disabled core dumps and restricted debugging. Avoid forking with active cache handles. Give both processes the same short, absolute, private directory on a local filesystem that supports file and directory sync. Use mode 0700, the same service user and trusted parent directories. Keep the full path to `<id>.sock` below 108 bytes. Reserve stdin on B for the inherited control channel.
3. **Warm A.** Create `cache::Cache::create_lru(limits)`. Use `cache::RetainedCodecShardMap::<String, u64>::from_retained_engine("metrics", cache)` to open the typed view. Write the encoded value with a TTL. Check the insertion result. Stop admission, account for every worker under the chosen [connection policy](policies.md), and release other cache handles and borrowed views. Wrap the last view's `into_retained_engine()` in a `cache::Slot`.
4. **Stage B.** Supply A with the trusted replacement command, a fresh increasing operation ID and the common profile. Call `upgrade.prepare_cached(command, op, budget, &mut slot, dir)`. B calls `cache::Pending::receive` with the matching TCP shape. The library checks the service peers on the private cache connection before pausing workers. Only use the native receive callback when the host can guarantee the [ShardMap custody contract](https://github.com/d-tietjen/shard-kv/blob/ab90b6972be1411d12abae14579d4fb41be6e567/crates/shardmap/README.md#same-host-service-succession-opt-in). An unsafe import requires trusted code, exclusive ownership of the backing and quiescent writers. A matching process ID and user alone cannot establish these conditions. Return the staged mapping without activating it.
5. **Decide once.** A calls `ready.abort()` to cancel or `ready.commit()` to bind both participants to B. For an abort, check the owner and take the original cache from the slot before resuming parked flows. For a commit, supervise B and call `confirm`. Follow the [recovery guide](recovery.md) on any error, including an uncertain commit.
6. **Rebuild B's local state.** A successful receive returns a pending operation. Only `pending.activate()` exposes the cache and TCP together. Reopen the typed view over `active.cache`, initialize new local counters, rebuild protocol state and register the sockets in `active.tcp` with the new runtime. Use the retained value to seed a fresh local object if needed. Do not rewrite the row just to restore it. A rewrite can change expiry and eviction order. Keep admission closed until the application is ready.
