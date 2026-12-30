# Changelog

## Releases

### 0.9.0

The optional [rolling supervisor](docs/supervisor.md) warms replacement processes under traffic. One worker can hand off its IPv4 server sockets while neighbors serve existing and new clients. Enable `supervisor` on both builds. The [example](examples/rolling.rs) shows a roll and return. The [recovery guide](docs/supervisor.md#recover-a-single-slot) and [ownership proof](verification/custody/README.md) cover interrupted upgrades. [Measurements](docs/supervisor.md#results) compare client latency and CPU cost with unchanged traffic at 256 and 4,096 connections. [PR #17](https://github.com/eden-dev-inc/live-handoff/pull/17)

### 0.8.0

The optional [management API](docs/management.md) accepts a signed native release, warms one candidate and routes selected requests to it. Roll back before commitment or promote that same process through the TCP handoff. The [two-build example](examples/managed.rs) exercises a health pause, rollback with 256 open connections, revoked permission and confirmation recovery. The [admission proof](verification/admission/README.md) checks both increasing numbers. A matching pre-commit cancellation now returns `ConnectionAborted` to the waiting worker. [PR #15](https://github.com/eden-dev-inc/live-handoff/pull/15)

## Development changes included in 0.8.0

### 0.7.0

[Check an upgrade and return](docs/versions.md) between registry 0.6.6 and the candidate package. The verifier follows one TCP connection and one mutually authenticated TLS connection per role through three round trips. Each move first tests refusal on an incompatible profile. A return starts a fresh process of the earlier build. [PR #14](https://github.com/eden-dev-inc/live-handoff/pull/14)

### 0.7.0-rc.1

A supervisor can [advance worker groups independently](docs/groups.md) under a fixed limit. A group with an uncertain outcome keeps its slot. Another group can promote or restore its own workers while a slow request stays on the original build. The traffic check exercises both TLS roles with a held request. The [latency report](docs/tls-measurements.md) gives every connection equal weight when comparing request tails. The timing tool defaults to smaller worker groups to reduce the number of sockets waiting for one process to exit. The [admission proof](verification/capacity/README.md) checks both bounds and the release verifier rejects a deliberately enlarged limit. [PR #13](https://github.com/eden-dev-inc/live-handoff/pull/13)

## Single-crate release

### 0.6.6

The [release check](verification/README.md) verifies seven Rust decisions from the exact archive. It also requires Lean to reject nine deliberately changed actions. The [TLS deployment checklist](docs/tls.md#deployment-checklist) separates this evidence from the checks a service operator must run with both builds. [PR #12](https://github.com/eden-dev-inc/live-handoff/pull/12)

## Development changes included in 0.6.6

Versions 0.6.0 through 0.6.5 were intermediate builds. Install 0.6.6 to get the combined changes.

### 0.6.5

The [recovery tests](docs/tls.md#interrupted-workers) interrupt both TLS roles during setup, staging, commit and activation. The original peer checks which build answered or observes closure when a fresh connection is required. [PR #11](https://github.com/eden-dev-inc/live-handoff/pull/11)

### 0.6.4

The [queue limits](verification/limits/README.md) and [write progress](verification/progress/README.md) checks now have proofs over unsigned byte counts. The packaged TLS tests use fresh local identities to exercise partial records, short writes, pending updates and refusals. [PR #10](https://github.com/eden-dev-inc/live-handoff/pull/10)

### 0.6.3

The [final transfer checks](verification/promotion/README.md) cover sealing, draining, operation identity and confirmation. Once a transfer is uncertain, a reply for a different operation cannot resolve it. Only a matching successor report can finish that handoff. [PR #9](https://github.com/eden-dev-inc/live-handoff/pull/9)

### 0.6.2

The [request routing proof](verification/routing/README.md) checks that a busy connection cannot start another request. Preview and admission share the same decision. A pause, rollback or new selection can change future work while the active exchange keeps its handler. [PR #8](https://github.com/eden-dev-inc/live-handoff/pull/8)

### 0.6.1

The [TLS ownership proof](verification/tls/README.md) now checks the Rust actions for both workers. Setup leaves the endpoint live. Only a prepared owner can roll back. Once the source releases it, a failed send cannot return it to service. The client and server APIs are unchanged. [PR #7](https://github.com/eden-dev-inc/live-handoff/pull/7)

### 0.6.0

Install a single `live-handoff` dependency for TCP, rollout and optional TLS. The crate includes the reviewed rustls source, notices and the Anneal and Lean verification guides. Enable `tls` to compile the embedded module. The default TCP graph still excludes the TLS provider.

The [benchmark data](docs/tls-measurements.md#results) now covers only the bundled TLS build. Compare promotion, rollback and steady traffic at 256 and 4,096 open connections, including delayed requests at 256.

**Migration.** Remove the separate TLS dependency and any Cargo patch. Continue importing configuration types from `live_handoff::tls::rustls`. These types now belong to Live Handoff. Rebuild applications that passed types from a separately compiled fork across their API boundary. See the [migration guide](docs/tls.md#enable-tls).

## Withdrawn registry versions

The earlier two-package layout and the 0.4.4 download have been retired. The following entries describe those builds for historical comparison.

### 0.5.0

Enable the optional [`tls` feature](docs/tls.md) to hand off an enrolled TLS 1.3 server or client on Linux. Cooperating workers can transfer bounded TLS queues and a pending key update. The supervisor supplies approved worker identities, the original socket and a single decision. The [rustls fork](rustls/README.md) lives in this repository and builds only when selected by the application. Default TCP features and the rollout proof inputs are unchanged.

The [TLS ownership proof](verification/tls/README.md) checks the shared receiver decision in `live-handoff-rustls 0.1.3` and models rollback and uncertain commit. The package includes the Lean sources and reproduction instructions. The two-build example now covers authorization revoked after commit.

Authenticate the replacement in the background with `Profile::preflight`. Keep serving on the same connection until `prepare_with`. The load example resumes each rolled-back socket independently and reports pooled request times, each client's longest wait and the pause through dispatch on the selected owner.

Attach optional fast-telemetry and Eden Logger observations to either TLS profile. The [continuous traffic example](docs/tls-measurements.md) compares promotion and rollback with steady service, including a separate slow exchange on a shared worker.

### 0.4.4

The first public release included TCP handoff, drain and recycle policies, progressive rollouts and rollback, plus optional cache retention, telemetry and logging. See the [two-build canary](README.md#try-it-locally) and [reproducible ownership proof](https://github.com/eden-dev-inc/live-handoff/blob/v0.4.4/verification/confirmation/README.md). The runtime, proof inputs and dependency versions are unchanged from 0.4.3.

## Earlier development versions

### 0.4.3

Isolate the [ownership confirmation decision](docs/rollout.md#promote-once) for an optional Anneal and Lean check. A stale confirmation cannot change the pending operation. If ownership is uncertain, the source stays closed even when a late cancellation arrives. The public API, refusal order, runtime dependencies and feature defaults are unchanged.

### 0.4.2

Release notes now use package versions as references. The [package check](docs/provenance.md#reproduce-a-candidate) verifies the latest changelog entry and the installation examples against the packaged version. Runtime behavior and dependencies are unchanged.

### 0.4.1

Run Live Handoff directly from a source checkout.

* Try the two-build canary and integrate the library, retained cache, metrics or logs without a registry release or CI artifact.
* Follow the [contributor guide](CONTRIBUTING.md) for reproducible reports and the [private reporting guide](SECURITY.md) for sensitive details. The runtime, feature defaults and wire format are unchanged.

### 0.4.0

Observe deployments with fast-telemetry and Eden Logger.

* Opt into [telemetry](docs/telemetry.md) for handler outcomes, rollout decisions, TCP ownership and optional cache activation. Default builds retain the TCP-only dependency graph.
* Trace requests from admission through completion, inspect individual preparation stages and see how workers park, drain and recover. Detect a committed cache dropped before activation.
* Enable [logging](docs/logging.md) to send typed events to the application's Eden Logger through a bounded queue. Inspect rejected log counts separately from request failures.
* Compare the packaged applications with collection off, with metrics and with both integrations using `bash scripts/verify-package.sh --telemetry`.

### 0.3.1

Prepare Live Handoff for external Rust applications.

* Use `live-handoff` in Cargo and `live_handoff` in Rust. Existing integrations pinned to the private `native-handoff` 0.3.0 archive can stay on that version.
* Compare two live handlers on the same connections and roll a canary back with `bash scripts/verify-package.sh --canary`.
* Follow the [deployment and rollback guide](docs/deploy.md) and reproduce the [latency examples](docs/latency.md) with `bash scripts/verify-package.sh --latency`.
* Resolve the optional ShardMap 0.12.1 cache from crates.io. Source checkouts and external consumers no longer need a local override.

### 0.3.0

Select request handlers progressively before transferring ownership.

* Preview and explicitly advance blue-green, sticky canary or Strangler Fig waves. Each exchange keeps its starting handler while peers switch independently.
* Enforce observation and expiry limits, pause or roll back future selections and reconcile final promotion with the existing ownership decision.
* Run the packaged rollout example with two independent builds on original TCP connections. Ordinary TCP and optional retained-cache upgrades need no rollout state.

### 0.2.0

Add optional retained-cache coordination.

* Enable `shardmap` on the existing package to stage TCP and one Format 5 cache under one recorded decision. The TCP-only wire exchange and public entry points remain available.
* Run two independent consumers through handoff, pre-commit abort, an incompatible cache budget and interrupted activation. The examples verify a live deadline and a fresh local counter.

### 0.1.0

Initial Linux TCP package.

* Choose handoff, dynamic drain, selective recycling after a deadline or full connection recycling.
* Stage an IPv4 server stream or proxy pair with bounded byte progress, an optional listener, explicit commitment and ownership readback.
* Run independent server, proxy, policy and measurement examples. Review recovery, retained-memory limits and package provenance.
