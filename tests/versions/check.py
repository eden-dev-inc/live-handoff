"""Repeat both directions on one synthetic peer per transport, using real service processes."""

import contextlib
import ctypes
from dataclasses import dataclass
import hashlib
import os
from pathlib import Path
import runpy
import secrets
import select
import signal
import socket
import struct
import sys
import tempfile

tls = runpy.run_path(str(Path(__file__).resolve().parents[2] / "scripts/verify-tls.py"))
expect = tls["expect"]
ROUNDS = 3
WAIT = 20


@dataclass(frozen=True)
class Build:
    version: str
    path: Path
    digest: bytes

    @classmethod
    def load(cls, side, version, transport):
        path = Path(f"pair-{side}", transport).resolve(strict=True)
        return cls(version, path, tls["digest"](path))


def verify_worker(seen, build, pid):
    exe = Path(f"/proc/{pid}/exe")
    if pid in seen or not exe.samefile(build.path) or tls["digest"](exe) != build.digest:
        raise RuntimeError("Expected a fresh process running the approved executable")
    seen.add(pid)


def exchange(peer, sequence, pid, build, *, split=False):
    # The TCP source consumes the prefix before parking. Only the successor
    # learns the second byte after the supervisor has observed retirement.
    frame = bytes([sequence, 255 - sequence])
    peer.sendall(frame[1:] if split else frame)
    expect(peer, struct.pack("!BI", sequence, pid) + build.version.encode())
    return sequence + 1


def exited(pid):
    fd = os.pidfd_open(pid)
    try:
        if not select.select([fd], [], [], WAIT)[0]:
            raise TimeoutError("TCP owner did not retire")
        if os.waitpid(pid, 0) != (pid, 0):
            raise RuntimeError("TCP worker failed")
    finally:
        os.close(fd)


@contextlib.contextmanager
def tcp_workers(a, b):
    # Upgrade starts its own child. Adopt that child at each source exit so
    # we can check its eventual exit as well, including the final generation.
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(36, 1, 0, 0, 0):  # PR_SET_CHILD_SUBREAPER, Linux
        raise OSError(ctypes.get_errno(), "cannot supervise the TCP workers")
    pid = os.posix_spawn(a.path, [a.path, b.path], os.environ, setpgroup=0)
    try:
        yield pid
    finally:
        # A failed admission can leave a child waiting for its first message.
        # Only signal the isolated test group while we still own a child.
        leftover = False
        with contextlib.suppress(ChildProcessError):
            while True:
                child, _ = os.waitpid(-pid, os.WNOHANG)
                leftover = True
                if not child:
                    with contextlib.suppress(ProcessLookupError):
                        os.killpg(pid, signal.SIGTERM)
                    os.waitpid(-pid, 0)
        if leftover and sys.exc_info()[0] is None:
            raise RuntimeError("Unexpected TCP worker left over")


def receive(host, size):
    data = bytearray()
    while len(data) < size:
        part = host.recv(size - len(data))
        if not part:
            raise RuntimeError("Incomplete worker report")
        data.extend(part)
    return bytes(data)


def tcp_cycle(a, b):
    seen = set()
    with (contextlib.ExitStack() as stack, socket.socket(socket.AF_UNIX) as listener):
        stack.callback(Path("supervisor.sock").unlink, missing_ok=True)
        listener.bind("supervisor.sock")
        listener.listen()
        listener.settimeout(WAIT)

        def admit(build, request):
            host, _ = listener.accept()
            stack.enter_context(host)
            host.settimeout(WAIT)
            pid, _, _ = struct.unpack("3i", host.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
            verify_worker(seen, build, pid)
            host.sendall(request)
            return host, pid

        first = stack.enter_context(tcp_workers(a, b))
        source, pid = admit(a, b"I" + bytes(8))
        assert first == pid
        port = int.from_bytes(receive(source, 2), "big")
        peer = stack.enter_context(socket.create_connection(("127.0.0.1", port), timeout=WAIT))
        inode = receive(source, 8)
        assert int.from_bytes(inode, "big")
        seq = exchange(peer, 1, pid, a)
        first_operation = secrets.randbits(63) + 1
        for step in range(2 * ROUNDS):
            denied = struct.pack("!cQ", b"D", first_operation + 2 * step)
            source.sendall(denied)
            refused, _ = admit(b, denied)
            expect(refused, b"N")
            expect(source, b"R")
            assert refused.recv(1) == b""
            seq = exchange(peer, seq, pid, a)

            promote = struct.pack("!cQ", b"U", first_operation + 2 * step + 1)
            source.sendall(promote)
            peer.sendall(bytes([seq]))
            successor, next_pid = admit(b, promote)
            expect(source, next_pid.to_bytes(4, "big"))
            exited(pid)
            assert source.recv(1) == b""
            expect(successor, inode)
            seq = exchange(peer, seq, next_pid, b, split=True)
            source, pid, a, b = successor, next_pid, b, a

        source.sendall(b"X")
        peer.shutdown(socket.SHUT_WR)
        assert peer.recv(1) == b""
        exited(pid)
        assert source.recv(1) == b""
        assert len(seen) == 1 + 4 * ROUNDS
        return seq - 1


def tls_cycle(a, b, role):
    inbound = role == "server"
    seen, operations = set(), set()
    policy = hashlib.sha256(b"loopback/echo/1" + tls["digest"]("server.der")
                            + tls["digest"]("app.der")).digest()
    with contextlib.ExitStack() as stack:
        with socket.create_server(("127.0.0.1", 0)) as listener:
            dialed = stack.enter_context(socket.create_connection(listener.getsockname(), timeout=WAIT))
            accepted = stack.enter_context(listener.accept()[0])
        # The listener is gone. Hold one dormant duplicate for each new worker.
        app, raw = (accepted, dialed) if inbound else (dialed, accepted)
        app.setblocking(True)
        raw.settimeout(WAIT)
        cookie = int.from_bytes(app.getsockopt(socket.SOL_SOCKET, getattr(socket, "SO_COOKIE", 57), 8),
                                sys.byteorder)

        def start(build, case):
            side = "source" if case == "initial" else "successor"
            worker, host = stack.enter_context(
                tls["worker"](build.path, role, side, case, app, "plain", {}))
            verify_worker(seen, build, worker.pid)
            return worker, host

        current, left = start(a, "initial")
        left.sendall(policy)
        peer = stack.enter_context(tls["peer_context"](inbound).wrap_socket(
            raw, server_side=not inbound, suppress_ragged_eofs=False,
            server_hostname="localhost" if inbound else None))
        assert peer.version() == "TLSv1.3" and peer.selected_alpn_protocol() == "echo/1"
        assert peer.cipher()[0] == "TLS_AES_128_GCM_SHA256"
        assert peer.getpeercert(binary_form=True) == Path("server.der" if inbound else "client.der").read_bytes()
        expect(left, b"A")
        seq = exchange(peer, 1, current.pid, a)
        for _ in range(2 * ROUNDS):
            for case in ("decline", "upgrade"):
                successor, right = start(b, case)
                op = secrets.token_bytes(32)
                assert any(op) and op not in operations
                operations.add(op)
                grant = tls["worker_grant"](op, policy, cookie, current, a.path, successor, b.path)
                left.sendall((b"D" if case == "decline" else b"U") + grant)
                expect(left, b"L")
                right.sendall(policy + grant)
                if case == "decline":
                    expect(right, b"N")
                    assert successor.wait(timeout=WAIT) == 0 and right.recv(1) == b""
                    expect(left, b"R")
                    seq = exchange(peer, seq, current.pid, a)
                else:
                    expect(left, b"P")
                    seq = exchange(peer, seq, current.pid, a)
                    expect(left, b"C")
                    # Deliberate exit hold for ordering only. Never time a
                    # handoff from this supervisor's notifications.
                    if select.select([right], [], [], 0.05)[0] or current.poll() is not None:
                        raise RuntimeError("Unexpected activation or early source exit")
                    left.sendall(b"X")
                    assert current.wait(timeout=WAIT) == 0 and left.recv(1) == b""
                    expect(right, b"A")
                    seq = exchange(peer, seq, successor.pid, b)
                    current, left, a, b = successor, right, b, a
                Path("transfer.sock").unlink()

        app.close()
        left.sendall(b"X")
        peer.unwrap().close()
        assert current.wait(timeout=WAIT) == 0 and left.recv(1) == b""
        assert len(seen) == 1 + len(operations) == 1 + 4 * ROUNDS
        return seq - 1


def main(reference, candidate):
    if reference == candidate:
        raise SystemExit("Expected distinct versions")
    os.umask(0o077)
    for transport in ("tcp", "tls"):
        a = Build.load("a", reference, transport)
        b = Build.load("b", candidate, transport)
        if a.digest == b.digest:
            raise SystemExit("Expected distinct worker builds")
        for build in (a, b):
            print(f"Worker {transport} {build.version} sha256={build.digest.hex()}", flush=True)
        with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp):
            if transport == "tls":
                tls["identities"]()
            for role in (("server", "client") if transport == "tls" else ("tcp",)):
                before = set(os.listdir("/proc/self/fd"))
                try:
                    replies = tcp_cycle(a, b) if role == "tcp" else tls_cycle(a, b, role)
                except Exception as exc:
                    exc.add_note(f"Version comparison failed for {role}")
                    raise
                if list(Path().glob("*.sock")) or set(os.listdir("/proc/self/fd")) != before:
                    raise RuntimeError("Leaked worker channel or transfer listener")
                assert replies == 1 + (4 if role == "tcp" else 6) * ROUNDS
                for old, new in ((a, b), (b, a)):
                    print(f"Qualified {role} {old.version} -> {new.version} "
                          f"moves={ROUNDS} refusals={ROUNDS}", flush=True)
                print(f"Cycle {role} peers=1 owners={1 + 2 * ROUNDS} replies={replies}", flush=True)


if __name__ == "__main__":
    if not __debug__ or len(sys.argv) != 3:
        raise SystemExit("Run through verify-package.sh with assertions and two versions")
    def stop(*_):
        raise TimeoutError("Version comparison stopped")

    signal.signal(signal.SIGTERM, stop)
    main(*sys.argv[1:])
