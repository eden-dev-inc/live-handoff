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


# Reuse the same bounded-field, histogram and JSON checks as TCP upgrades.
metrics = runpy.run_path(str(Path(__file__).with_name("verify-telemetry.py")))


def check_observations(mode, role, side, case, body):
    if mode == "plain":
        if body:
            raise RuntimeError("Unexpected output from the plain worker")
        return
    prefix = f"tls_{role}_"
    refused = case in {"refuse", "over-limit"}
    if side == "source":
        steps = ["prepare"]
        if not refused:
            steps.append("rollback" if case == "rollback" else "commit")
    else:
        steps = ["stage"]
        if not refused:
            steps.append("await_commit")
            if case != "rollback":
                steps += ["wait_for_exit", "reauthorize"]
                if case != "revoked":
                    steps.append("activate")
    failed = refused or (side == "successor" and case in {"rollback", "revoked"})
    labels = [prefix + step for step in steps]
    errors = labels[-1:] if failed else []
    reports = re.findall(rf"^# BEGIN {side}\n(.*?)^# END {side}$", body, re.M | re.S)
    if len(reports) != 1:
        raise RuntimeError("Expected one worker report")
    series = metrics["parse"](reports[0])
    metrics["check"](series, "control_duration_nanoseconds_count", labels)
    metrics["check"](series, "control_errors_total", errors)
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
def worker(binary, role, side, case, tcp, mode):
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
            if proc.wait(timeout=10) != 0:
                raise RuntimeError(f"{side} exited with {proc.returncode}")
            report.seek(0)
            check_observations(mode, role, side, case, report.read().decode())
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()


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


def exercise(old, new, role, case, mode):
    # There is only one TCP accept. Drop the listener before either worker starts.
    with socket.create_server(("127.0.0.1", 0)) as listener:
        dialed = socket.create_connection(listener.getsockname(), timeout=20)
        accepted, _ = listener.accept()
    inbound = role == "server"
    app, peer = (accepted, dialed) if inbound else (dialed, accepted)
    app.setblocking(True)
    peer.settimeout(20)
    ctx = peer_context(inbound)
    rollback = case in {"refuse", "rollback", "over-limit"}
    buffered = case in {"buffered", "over-limit"}
    cookie = int.from_bytes(app.getsockopt(socket.SOL_SOCKET, getattr(socket, "SO_COOKIE", 57), 8),
                            sys.byteorder)
    with app, peer, worker(old, role, "source", case, app, mode) as (a, left), \
            worker(new, role, "successor", case, app, mode) as (b, right):
        app.close()
        # The supervisor binds both workers to the original socket, identities
        # and policy. Each gets its grant directly over its own inherited channel.
        grant = struct.pack("!32s32sQ32sI32s32sI32s32s32s",
                            secrets.token_bytes(32), hashlib.sha256(b"loopback/echo/1").digest(),
                            cookie, digest("client.der"),
                            a.pid, digest(old), digest("source.der"),
                            b.pid, digest(new), digest("successor.der"), digest("server.der"))
        left.sendall(grant)
        with ctx.wrap_socket(peer, server_side=not inbound, suppress_ragged_eofs=False,
                             server_hostname="localhost" if inbound else None) as stream:
            if stream.selected_alpn_protocol() != "echo/1" or stream.version() != "TLSv1.3":
                raise RuntimeError("Unexpected application protocol")
            expected = Path("server.der" if inbound else "client.der").read_bytes()
            if stream.getpeercert(binary_form=True) != expected:
                raise RuntimeError("Unexpected application identity")
            stream.sendall(b"ABC" if buffered else b"A")
            expect(stream, b"B")  # Build 1 answered A.
            expect(left, b"P")
            right.sendall(grant)
            if rollback:
                expect(left, b"R")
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
                    try:
                        if stream.recv(1):
                            raise RuntimeError("Unexpected reply after revocation")
                    except ssl.SSLEOFError:
                        pass  # No active endpoint remains to send close_notify.
                else:
                    expect(right, b"A")
            if case != "revoked":
                finish(stream, buffered, rollback)
    Path("transfer.sock").unlink()
    owner = "closed" if case == "revoked" else "source" if rollback else "successor"
    if mode == "plain":
        print(f"tls role={role} case={case} replies={1 if case == 'revoked' else 9} owner={owner}")


def finish(stream, buffered, rollback):
    stream.sendall(b"DEFGHI" if buffered else b"BCDEFGHI")
    expect(stream, b"CDEFGHIJ" if rollback else b"DEFGHIJK")
    # Both sides must exchange close_notify. Reject truncation and
    # leftover application bytes, even if all nine replies arrived.
    stream.unwrap().close()


def main(old, new, mode="plain"):
    if digest(old) == digest(new):
        raise RuntimeError("Use two distinct worker builds")
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp):
        identities()
        for role in ("server", "client"):
            for case in ("idle", "buffered", "over-limit", "update", "rollback", "refuse", "revoked"):
                exercise(old, new, role, case, mode)
    if mode != "plain":
        print(f"TLS {mode} verified 14 ownership scenarios and their observed steps")


if __name__ == "__main__":
    if not __debug__ or len(sys.argv) not in {3, 4}:
        raise SystemExit("Run with assertions and two workers, optionally followed by a mode")
    mode = sys.argv[3] if len(sys.argv) == 4 else "plain"
    if mode not in {"plain", "telemetry", "logging", "pressure"}:
        raise SystemExit("Unknown observation mode")
    main(Path(sys.argv[1]).resolve(strict=True), Path(sys.argv[2]).resolve(strict=True), mode)
