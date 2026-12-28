# Report a security concern privately

If a live upgrade has an uncertain owner, keep admission closed on both sides and follow the [recovery guide](docs/recovery.md). Preserve the operation record locally. Never resend a write with an unknown outcome.

## Where to report

1. Use [GitHub private reporting](https://github.com/eden-dev-inc/live-handoff/security/advisories/new) when GitHub offers **Report a vulnerability** for this repository.
2. If that option is unavailable, email [Eden support](mailto:support@eden.dev) with the subject **Live Handoff private reporting contact**. Ask for a private channel to reach the maintainers. Send only the routing request until a maintainer confirms the channel.

Keep sensitive details out of public issues, pull requests, discussions and CI logs.

## What to include

In the private channel, share the full Git commit or crate version, enabled features, Linux architecture and Rust version. Describe the expected owner, observed transition and impact. If possible, include a small reproduction with synthetic data on loopback connections. Remove credentials, production traffic, private addresses and identifiers from examples and logs.

## Scope

For [managed upgrades](docs/management.md), describe the affected step and whether the transfer was committed. The service authenticates callers, pins the release verification key and owns its private staging directory and process supervision. Keep uploaded executables, signing material, operator identities and machine paths out of reports.

Live Handoff supports Linux x86-64 and cooperating processes. The service launches its own trusted, compatible successor. The host chooses the executable, enforces local access policy, supervises processes and validates application state. Include the versions of both applications if a report depends on a particular pair.

For [TLS handoff](docs/tls.md), include the Live Handoff version and both worker build identifiers, the enabled features, the role and the last confirmed phase. Keep certificate material, private keys, connection state and payloads out of reports. Report issues specific to this fork here. Follow [upstream reporting instructions](https://github.com/rustls/rustls/security/policy) for issues that also affect upstream rustls.
