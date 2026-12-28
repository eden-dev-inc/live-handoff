#!/usr/bin/env python3
"""Exercise two packaged Rust workers against an unchanged OpenSSL peer."""

import contextlib
import hashlib
import os
from pathlib import Path
import re
import runpy
import secrets
import select
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
from time import monotonic_ns


def openssl(*args):
    subprocess.run(["openssl", *args], check=True, capture_output=True)


def identities():
    """Generate fresh short-lived test identities. Nothing is stored in Git."""
    for ca, server, client in (("app", "server", "client"), ("control", "source", "successor")):
        openssl("req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
                "-nodes", "-days", "1", "-subj", f"/CN={ca}", "-keyout", ca + ".pem",
                "-addext", "basicConstraints=critical,CA:TRUE", "-out", ca + ".crt")
        for identity, purpose in ((server, "serverAuth"), (client, "clientAuth")):
            Path("extensions").write_text(
                "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\n"
                f"extendedKeyUsage={purpose}\nsubjectAltName=DNS:localhost\n")
            openssl("req", "-new", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
                    "-nodes", "-subj", f"/CN={identity}", "-keyout", identity + ".pem",
                    "-out", "request")
            openssl("x509", "-req", "-in", "request", "-CA", ca + ".crt", "-CAkey",
                    ca + ".pem", "-CAcreateserial", "-days", "1", "-extfile", "extensions",
                    "-out", identity + ".crt")
            openssl("pkcs8", "-topk8", "-nocrypt", "-in", identity + ".pem",
                    "-outform", "DER", "-out", identity + ".key")
        for name in (ca, server, client):
            openssl("x509", "-in", name + ".crt", "-outform", "DER", "-out", name + ".der")


def digest(path):
    return hashlib.sha256(Path(path).read_bytes()).digest()


def worker_grant(operation, policy, cookie, a, old, b, new):
    """Approve this socket and policy for exactly one pair of running test workers."""
    return struct.pack("!32s32sQ32sI32s32sI32s32s32s",
                       operation, policy, cookie, digest("client.der"),
                       a.pid, digest(old), digest("source.der"),
                       b.pid, digest(new), digest("successor.der"), digest("server.der"))


# Reuse the same bounded-field, histogram and JSON checks as TCP upgrades.
metrics = runpy.run_path(str(Path(__file__).with_name("verify-telemetry.py")))


def check_observations(mode, role, side, case, body, intervals):
    if mode == "plain":
        if body:
            raise RuntimeError("Unexpected output from the plain worker")
        return
    if case.startswith("live-interrupt-"):
        steps, errors = interrupted_steps(side, case.removeprefix("live-interrupt-"))
        return check_report(mode, role, side, body, intervals, steps, errors)
    live = case.startswith("live-")
    case = case.removeprefix("live-")
    refused = case in {"refuse", "over-limit", "misbound"}
    recovered = refused or case in {"rollback", "declined"}
    steps, errors = [], []
    if side == "source":
        if live:
            steps.append("preflight")
        if case == "declined":
            errors.append("preflight")
        else:
            steps.append("prepare")
            if refused:
                errors.append("prepare")
            else:
                steps.append("rollback" if case == "rollback" else "commit")
    else:
        if case != "declined" and (live or case != "refuse"):
            steps.append("accept")
            if case == "over-limit" and not live:
                # The legacy source refuses before opening control TLS.
                errors.append("accept")
        steps.append("stage")
        if case == "declined" or refused:
            errors.append("stage")
        else:
            steps.append("await_commit")
            if case == "rollback":
                errors.append("await_commit")
            else:
                steps += ["wait_for_exit", "reauthorize"]
                if case == "revoked":
                    errors.append("reauthorize")
                else:
                    steps.append("activate")
    if (side == "source") == recovered:
        if case == "revoked":
            steps.append("failed_attempt")
            errors.append("failed_attempt")
        elif case == "rollback":
            steps.append("rollback_pause")
        elif refused:
            steps.append("refused_pause")
        elif case != "declined":
            steps.append("promote_pause")
        steps.append("cleanup")
    check_report(mode, role, side, body, intervals, steps, errors)


def interrupted_steps(side, case):
    """Only workers that exited normally can report their completed phases."""
    if side == "source":
        if case == "cancel-setup":
            return ["preflight"], []
        source = ["preflight", "prepare"]
        if case in {"peer-loss", "boundary-expiry"}:
            return source, ["prepare"]
        if case == "cancel-ready":
            return source + ["rollback"], []
        return source + ["commit"], ["commit"] if case == "signal-error" else []
    receiver = ["accept", "stage"]
    if case in {"cancel-setup", "boundary-expiry"}:
        return receiver, ["stage"]
    if case == "source-loss":
        return receiver + ["await_commit"], ["await_commit"]
    receiver += ["await_commit", "wait_for_exit"]
    if case == "exit-expiry":
        return receiver, ["wait_for_exit"]
    return receiver + ["reauthorize", "activate"], []


def check_report(mode, role, side, body, intervals, steps, errors):
    prefix = f"tls_{role}_"
    labels = [prefix + step for step in steps]
    errors = [prefix + step for step in errors]
    reports = re.findall(rf"^# BEGIN {side}\n(.*?)^# END {side}$", body, re.M | re.S)
    if len(reports) != 1:
        raise RuntimeError("Expected one worker report")
    series = metrics["parse"](reports[0])
    metrics["check"](series, "control_duration_nanoseconds_count", labels)
    metrics["check"](series, "control_errors_total", errors)
    if intervals:
        for step, duration in intervals.items():
            assert series["control_duration_nanoseconds_sum"][prefix + step] == duration
    logs = metrics["log_blocks"](body)
    if mode == "telemetry":
        assert not logs
    elif mode == "pressure":
        assert logs == [(side, "")]
        metrics["check"](series, "log_rejections_total", ["full"] * len(labels))
    else:
        assert len(logs) == 1 and logs[0][0] == side
        events = metrics["verify_logs"](series, logs[0][1])
        assert events == [("LH101" if label in errors else "LH100", label) for label in labels]


@contextlib.contextmanager
def worker(binary, role, side, case, tcp, mode, intervals, expected_exit=0):
    host, child = socket.socketpair()
    with host, child, tempfile.TemporaryFile() as report:
        host.settimeout(20)
        env = os.environ.copy()
        env.pop("TLS_DEMO_FULL_QUEUE", None)
        if mode == "pressure":
            env["TLS_DEMO_FULL_QUEUE"] = "1"
        env["EDEN_LOG_LEVEL"] = "debug;info;warn;error"
        proc = subprocess.Popen([binary, role, side, case], stdin=tcp, stdout=child,
                                stderr=report, env=env)
        child.close()
        try:
            yield proc, host
            if proc.wait(timeout=10) != expected_exit:
                raise RuntimeError(f"{side} exited with {proc.returncode}")
            report.seek(0)
            body = report.read().decode()
            if expected_exit == 0:
                check_observations(mode, role, side, case, body, intervals)
            elif body:
                raise RuntimeError("Unexpected report from a stopped worker")
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=5)


def expect(stream, value):
    for byte in value:
        if stream.recv(1) != bytes([byte]):
            raise RuntimeError("Missing or out-of-order byte")


def peer_context(inbound):
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT if inbound else ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ctx.maximum_version = ssl.TLSVersion.TLSv1_3
    ctx.set_alpn_protocols(["echo/1"])
    ctx.verify_mode = ssl.CERT_REQUIRED
    ctx.load_verify_locations("app.crt")
    name = "client" if inbound else "server"
    ctx.load_cert_chain(name + ".crt", name + ".pem")
    if not inbound:
        ctx.num_tickets = 0
    return ctx


@contextlib.contextmanager
def connection(old, new, role, scenario, mode, source_report, receiver_report, exits=(0, 0)):
    """Keep both worker processes tied to one authenticated peer until cleanup."""
    live = scenario.startswith("live-")
    case = scenario.removeprefix("live-")
    # One application connection. The mismatch test also supplies a dormant
    # unrelated socket. No listener remains open when either worker starts.
    with socket.create_server(("127.0.0.1", 0)) as listener:
        dialed = socket.create_connection(listener.getsockname(), timeout=20)
        accepted, _ = listener.accept()
        if case == "misbound":
            other = socket.create_connection(listener.getsockname(), timeout=20)
            alternate, _ = listener.accept()
    inbound = role == "server"
    app, peer = (accepted, dialed) if inbound else (dialed, accepted)
    app.setblocking(True)
    peer.settimeout(20)
    ctx = peer_context(inbound)
    buffered = case in {"buffered", "over-limit"}
    duplicate = alternate if case == "misbound" else app
    cookie = int.from_bytes(duplicate.getsockopt(socket.SOL_SOCKET, getattr(socket, "SO_COOKIE", 57), 8),
                            sys.byteorder)
    with contextlib.ExitStack() as stack:
        stack.callback(Path("transfer.sock").unlink, missing_ok=True)
        stack.enter_context(app)
        stack.enter_context(peer)
        if case == "misbound":
            stack.enter_context(alternate)
            stack.enter_context(other)
        a, left = stack.enter_context(worker(
            old, role, "source", scenario, app, mode, source_report, exits[0]))
        b, right = stack.enter_context(worker(
            new, role, "successor", scenario, duplicate, mode, receiver_report, exits[1]))
        app.close()
        duplicate.close()
        # The supervisor binds both workers to the original socket, identities
        # and policy. Each gets its grant directly over its own inherited channel.
        grant = worker_grant(secrets.token_bytes(32), hashlib.sha256(b"loopback/echo/1").digest(),
                             cookie, a, old, b, new)
        left.sendall(grant)
        with ctx.wrap_socket(peer, server_side=not inbound, suppress_ragged_eofs=False,
                             server_hostname="localhost" if inbound else None) as stream:
            if stream.selected_alpn_protocol() != "echo/1" or stream.version() != "TLSv1.3":
                raise RuntimeError("Unexpected application protocol")
            expected = Path("server.der" if inbound else "client.der").read_bytes()
            if stream.getpeercert(binary_form=True) != expected:
                raise RuntimeError("Unexpected application identity")
            stream.sendall(b"ABC" if buffered and not live else b"A")
            expect(stream, b"B")  # Build 1 answered A.
            expect(left, b"P")
            right.sendall(grant)
            if live:
                expect(right, b"D")
                expect(left, b"W")
                # B cannot even start control TLS until both replies arrive.
                for byte in b"BC":
                    stream.sendall(bytes([byte]))
                    expect(stream, bytes([byte + 1]))
                expect(left, b"F")
                right.sendall(b"G")
            yield a, left, b, right, stream


def exercise(old, new, role, scenario, mode):
    live = scenario.startswith("live-")
    case = scenario.removeprefix("live-")
    rollback = case in {"refuse", "rollback", "over-limit", "misbound", "declined"}
    buffered = case in {"buffered", "over-limit"}
    source_report, receiver_report = {}, {}
    with connection(old, new, role, scenario, mode, source_report, receiver_report) as pair:
        a, left, b, right, stream = pair
        first = 3 if live else 1
        if live and case != "declined":
            expect(left, b"H")
            stream.sendall(b"DEF" if buffered else b"D")
            expect(stream, b"E")
            first += 1
        if case != "declined":
            expect(left, b"S")
            start = monotonic_ns()
        if rollback:
            expect(left, b"R")
            ready = monotonic_ns()
            expect(right, b"N")
        else:
            expect(left, b"C")
            if select.select([right], [], [], 0.05)[0]:
                raise RuntimeError("Successor became active before source exit")
            left.sendall(b"X")
            if a.wait(timeout=10) != 0:
                raise RuntimeError("Source failed after commit")
            if case == "revoked":
                # Commit is irreversible. The final policy check denied B.
                # Losing this connection must not produce a second owner.
                expect(right, b"N")
                ready = monotonic_ns()
            else:
                expect(right, b"A")
                ready = monotonic_ns()
        # Only the test supervisor needs these notification times. They
        # include the deliberate hold and are never benchmark inputs.
        report, target = (source_report, left) if rollback else (receiver_report, right)
        if case != "declined":
            step = ("failed_attempt" if case == "revoked" else
                    "rollback_pause" if case == "rollback" else
                    "refused_pause" if rollback else "promote_pause")
            report[step] = ready - start
        cleanup = monotonic_ns()
        Path("transfer.sock").unlink()
        report["cleanup"] = monotonic_ns() - cleanup
        if mode != "plain":
            for duration in report.values():
                target.sendall(duration.to_bytes(8, "big"))
        if case == "revoked":
            # B still holds its dormant stdin descriptor until reporting
            # completes. Check EOF only after delivering the observation.
            try:
                if stream.recv(1):
                    raise RuntimeError("Unexpected reply after revocation")
            except ssl.SSLEOFError:
                pass  # No active endpoint remains to send close_notify.
        else:
            finish(stream, first, buffered, rollback)
    owner = "closed" if case == "revoked" else "source" if rollback else "successor"
    if mode == "plain":
        replies = first if case == "revoked" else first + 8
        print(f"tls role={role} case={scenario} replies={replies} owner={owner}")


def finish(stream, first, buffered, rollback):
    requests = bytes(range(65 + first, 65 + first + 8))
    stream.sendall(requests[2:] if buffered else requests)
    expect(stream, bytes(byte + (1 if rollback else 2) for byte in requests))
    # Both sides must exchange close_notify. Reject truncation and
    # leftover application bytes, even if all replies arrived.
    stream.unwrap().close()


def main(old, new, mode="plain"):
    if digest(old) == digest(new):
        raise RuntimeError("Use two distinct worker builds")
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp):
        identities()
        original = ("idle", "buffered", "over-limit", "update", "rollback", "refuse", "revoked")
        live = tuple("live-" + case for case in (*original, "misbound", "declined"))
        scenarios = original + live
        for role in ("server", "client"):
            for case in scenarios:
                try:
                    exercise(old, new, role, case, mode)
                except Exception as exc:
                    exc.add_note(f"{role} {case} ({mode})")
                    raise
    if mode != "plain":
        print(f"TLS {mode} verified {2 * len(scenarios)} ownership scenarios and their observed steps")


if __name__ == "__main__":
    if not __debug__ or len(sys.argv) not in {3, 4}:
        raise SystemExit("Run with assertions and two workers, optionally followed by a mode")
    mode = sys.argv[3] if len(sys.argv) == 4 else "plain"
    if mode not in {"plain", "telemetry", "logging", "pressure"}:
        raise SystemExit("Unknown observation mode")
    main(Path(sys.argv[1]).resolve(strict=True), Path(sys.argv[2]).resolve(strict=True), mode)
