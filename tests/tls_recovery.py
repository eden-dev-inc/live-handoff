"""Interrupt synthetic workers at observed TLS handoff boundaries on Linux."""

import contextlib
import os
from pathlib import Path
import runpy
import select
import signal
import ssl
import sys
import tempfile

fixture = runpy.run_path(str(Path(__file__).resolve().parents[1] / "scripts" / "verify-tls.py"))
expect = fixture["expect"]
# The third field names the test worker deliberately stopped by the supervisor.
CASES = (
    ("cancel-setup", "source", None),
    ("peer-loss", "source", "successor"),
    ("boundary-expiry", "source", None),
    ("cancel-ready", "source", "successor"),
    ("source-loss", "cold", "source"),
    ("signal-error", "cold", "successor"),
    ("missing-report", "successor", None),
    ("exit-delay", "successor", None),
    ("exit-expiry", "cold", None),
    ("post-commit", "cold", "successor"),
    ("post-activation", "cold", "successor"),
)


def interrupt(process):
    if process.poll() is not None:
        raise RuntimeError("Worker exited before the requested interruption")
    process.kill()
    if process.wait(timeout=5) != -signal.SIGKILL:
        raise RuntimeError("Interrupted worker did not stop")


def expect_closed(stream):
    # A forced stop can close the TCP connection without close_notify.
    # A timeout, application byte or an unrelated TLS error is a failure.
    try:
        if stream.recv(1):
            raise RuntimeError("Unexpected application bytes after worker loss")
    except (ssl.SSLEOFError, ConnectionResetError, BrokenPipeError):
        pass


def observe_exit(a, left, b, right, stream, case):
    """K means B has read commit. E and T distinguish exit from timeout."""
    if case == "missing-report":
        if a.wait(timeout=10) != 0 or left.recv(1):
            raise RuntimeError("Expected A to exit without reporting its decision")
        expect(right, b"KEA")
        return
    expect(left, b"C")
    expect(right, b"K")
    if a.poll() is not None:
        raise RuntimeError("Expected the source process to remain alive")
    if case == "post-commit":
        interrupt(b)
    elif case == "exit-expiry":
        expect(right, b"TN")
        if a.poll() is not None:
            raise RuntimeError("The source exited before the deadline check")
    elif case == "exit-delay":
        # Queue real work while both TLS endpoints must remain parked.
        stream.sendall(b"EFGHIJKL")
        if stream.pending() or select.select([right, stream], [], [], 0.1)[0]:
            raise RuntimeError("Replacement or application progressed before source exit")
    left.sendall(b"X")
    if a.wait(timeout=10) != 0:
        raise RuntimeError("Source failed to retire")
    if case in {"exit-delay", "post-activation"}:
        expect(right, b"EA")
        if case == "post-activation":
            interrupt(b)


def deadline(_signal, _frame):
    raise TimeoutError("Interruption exceeded the case budget")


def exercise(old, new, role, case, owner, stopped, mode):
    exits = tuple(-signal.SIGKILL if side == stopped else 0 for side in ("source", "successor"))
    before = set(os.listdir("/proc/self/fd"))
    scenario = "live-interrupt-" + case
    with fixture["connection"](old, new, role, scenario, mode, {}, {}, exits) as pair:
        a, left, b, right, stream = pair
        expect(left, b"H")  # A has completed authentication and still serves.
        if case == "peer-loss":
            interrupt(b)
        stream.sendall(b"D")
        expect(stream, b"E")
        if case != "cancel-setup":
            expect(left, b"S")  # A has reached its application boundary.
        if case in {"cancel-ready", "source-loss", "signal-error"}:
            expect(left, b"Y")  # Ready, before calling commit.
            if case == "source-loss":
                interrupt(a)
                expect(right, b"N")
            else:
                interrupt(b)
                left.sendall(b"R" if case == "cancel-ready" else b"C")
                if case == "signal-error":
                    expect(left, b"U")  # Commit returned an error. A has no owner.
        if owner == "source":
            expect(left, b"R")
            if not stopped:
                expect(right, b"N")
            fixture["finish"](stream, 4, False, True)
        else:
            if case not in {"source-loss", "signal-error"}:
                observe_exit(a, left, b, right, stream, case)
            if owner == "cold":
                expect_closed(stream)
            elif case == "exit-delay":
                expect(stream, b"GHIJKLMN")  # Only B answered the queued work.
                stream.unwrap().close()
            else:
                fixture["finish"](stream, 4, False, False)
        # No extra promotion, cancellation or service notification is legal.
        for process, control in ((a, left), (b, right)):
            process.wait(timeout=10)
            if control.recv(1):
                raise RuntimeError("Unexpected worker notification")
    if Path("transfer.sock").exists() or set(os.listdir("/proc/self/fd")) != before:
        raise RuntimeError("Leaked supervisor descriptor or listener")
    replies = 4 if owner == "cold" else 12
    print(f"recovery role={role} case={case} replies={replies} owner={owner}", flush=True)


def main(old, new, mode):
    if fixture["digest"](old) == fixture["digest"](new):
        raise RuntimeError("Use two distinct worker builds")
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as directory, contextlib.chdir(directory):
        fixture["identities"]()
        for role in ("server", "client"):
            for case, owner, stopped in CASES:
                signal.alarm(30)
                try:
                    exercise(old, new, role, case, owner, stopped, mode)
                except Exception as exc:
                    exc.add_note(f"{role} {case} ({mode})")
                    raise
                finally:
                    signal.alarm(0)
    print("Verified", 2 * len(CASES), "TLS interruption outcomes", mode)


if __name__ == "__main__":
    if not __debug__ or len(sys.argv) != 4 or sys.argv[3] not in {"plain", "logging"}:
        raise SystemExit("Supply both TLS workers and the matching plain or logging mode")
    signal.signal(signal.SIGALRM, deadline)
    main(Path(sys.argv[1]).resolve(strict=True), Path(sys.argv[2]).resolve(strict=True), sys.argv[3])
