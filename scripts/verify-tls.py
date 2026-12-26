#!/usr/bin/env python3
"""Exercise two packaged Rust workers against an unchanged OpenSSL peer."""

import contextlib
import hashlib
import os
from pathlib import Path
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


@contextlib.contextmanager
def worker(binary, role, side, case, tcp):
    host, child = socket.socketpair()
    with host, child:
        host.settimeout(20)
        proc = subprocess.Popen([binary, role, side, case], stdin=tcp, stdout=child)
        child.close()
        try:
            yield proc, host
            if proc.wait(timeout=10) != 0:
                raise RuntimeError(f"{side} exited with {proc.returncode}")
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


def exercise(old, new, role, case):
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
    with app, peer, worker(old, role, "source", case, app) as (a, left), \
            worker(new, role, "successor", case, app) as (b, right):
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
    print(f"tls role={role} case={case} replies={1 if case == 'revoked' else 9} owner={owner}")


def finish(stream, buffered, rollback):
    stream.sendall(b"DEFGHI" if buffered else b"BCDEFGHI")
    expect(stream, b"CDEFGHIJ" if rollback else b"DEFGHIJK")
    # Both sides must exchange close_notify. Reject truncation and
    # leftover application bytes, even if all nine replies arrived.
    stream.unwrap().close()


def main(old, new):
    if digest(old) == digest(new):
        raise RuntimeError("Use two distinct worker builds")
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp):
        identities()
        for role in ("server", "client"):
            for case in ("idle", "buffered", "over-limit", "update", "rollback", "refuse", "revoked"):
                exercise(old, new, role, case)


if __name__ == "__main__":
    main(*(Path(arg).resolve(strict=True) for arg in sys.argv[1:]))
