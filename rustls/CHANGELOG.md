# Changelog

## Standalone package history

Starting with Live Handoff 0.6.0 this source is an embedded module. See the [main changelog](../CHANGELOG.md) for subsequent changes.

### 0.1.3

Run `Profile::preflight` while the enrolled endpoint keeps serving. At a request boundary, `prepare_with` consumes the single-use control channel and checks the current connection. Both roles retain `prepare` and the same wire format, commit, source exit and authorization checks. The optional observer can time setup separately.

### 0.1.2

Both TLS profiles accept an optional observer for handoff timings and outcomes. Observations exclude application data and identifiers. The wire format and ownership checks are unchanged.

### 0.1.1

Both receiving roles use the same decision for commit, source exit and final authorization. Live Handoff 0.5.0 supplies the [Lean proof](https://github.com/eden-dev-inc/live-handoff/blob/main/verification/tls/README.md). The wire format and public API are unchanged.

## Earlier development versions

### 0.1.0

Add opt-in TLS 1.3 server and client handoff, bounded buffers and key updates to the rustls 0.23.48 library.
