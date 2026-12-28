"""A partial reply must not block another connection or reset its timer."""

from concurrent.futures import ThreadPoolExecutor
import contextlib
import os
from pathlib import Path
from types import SimpleNamespace
import runpy
import selectors
import socket
import tempfile
import threading

driver = runpy.run_path(str(Path(__file__).resolve().parents[1] / "scripts" / "measure-tls.py"))
fixture = driver["fixture"]


def exercise(inbound):
    progressed = threading.Event()

    class Trial:
        mode = "promote"
        remaining = 2
        started = silence = 0

        def start(self, stamp):
            self.started = stamp

    group = Trial()
    # One group, so this check needs no external scheduler.
    group.members = []

    class Probe(driver["Peer"]):
        def send(self):
            sent = super().send()
            self.original_send = self.start
            return sent

        def reply(self, measuring):
            stamp = super().reply(measuring)
            if self is group.members[0] and self.after == 1:
                if not progressed.is_set() or self.first_rtt != stamp - self.original_send:
                    raise AssertionError("missing progress or lost request time")
            if self is group.members[1] and group.members[0].pending:
                progressed.set()
            return stamp

    def echo(sock, delayed):
        with sock, app.wrap_socket(sock, server_side=inbound,
                                   server_hostname=None if inbound else "localhost") as stream:
            while True:
                packet = stream.recv(8)
                if packet == driver["STOP"]:
                    stream.unwrap().close()
                    return
                if len(packet) != 8:
                    raise ValueError("expected a complete request")
                after = bool(group.started)
                if delayed and after:
                    # Withhold the suffix until the driver handles a reply
                    # from the other peer after consuming this prefix.
                    stream.sendall(packet[:4])
                    if not progressed.wait(10):
                        raise TimeoutError("partial reply blocked the other connection")
                    packet = packet[4:]
                    delayed = False
                stream.sendall(packet + (b"\x82" if after else b"\x01"))

    app = fixture["peer_context"](not inbound)
    peer = fixture["peer_context"](inbound)
    with ThreadPoolExecutor(max_workers=2) as pool, contextlib.ExitStack() as stack:
        workers = []
        for delayed in (True, False):
            left, right = socket.socketpair()
            left.settimeout(10)
            right.settimeout(10)
            workers.append(pool.submit(echo, left, delayed))
            with right:
                stream = stack.enter_context(peer.wrap_socket(
                    right, server_side=not inbound, server_hostname="localhost" if inbound else None))
            group.members.append(Probe(stream, group))
        with selectors.DefaultSelector() as selector:
            row = {}
            driver["drive"](selector, [group], None, row)
            assert row["socket_p99_ns"] == driver["quantiles"](
                driver["quantiles"](p.samples)[2] for p in group.members
            )
            assert row["min_samples_per_socket"] == min(len(p.samples) for p in group.members)
        for worker in workers:
            worker.result()


def tail_latency():
    # The busier socket hides the slow one in a pooled p99. The slow
    # socket has one additional outlier, so its own p99 differs from its max.
    busy = SimpleNamespace(samples=[1] * 20_000)
    slow = SimpleNamespace(samples=[40] * 99 + [90])
    report = driver["request_times"]([busy, slow])
    assert report["rtt_ns"][2] == 1
    assert report["socket_p99_ns"] == [1, 40, 40, 40]
    assert report["worst_rtt_ns"][2] == 90
    assert report["min_samples_per_socket"] == 100
    assert slow.rtt_ns[2] == 40
    assert driver["default_group_size"](256) == 8
    assert driver["default_group_size"](4096) == 16


if __name__ == "__main__":
    tail_latency()
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp):
        fixture["identities"]()
        for inbound in (True, False):
            exercise(inbound)
    print("Partial TLS replies preserved progress and timing in both roles")
