#!/usr/bin/env python3
"""Exercise the packaged Rust pool with independent, numbered loopback clients."""

import argparse
from contextlib import contextmanager
import gc
import hashlib
import heapq
import json
import math
import os
from pathlib import Path
import select
import selectors
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import time


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


class Pool:
    def __init__(self, proc):
        self.proc = proc
        self.port = int(self.line())
        self.sequence = 0

    def line(self):
        require(select.select([self.proc.stdout], [], [], 40)[0], "controller timeout")
        result = self.proc.stdout.readline().decode().strip()
        require(result, "controller closed")
        return result

    def send(self, command):
        self.proc.stdin.write((command + "\n").encode())

    def reply(self):
        line = self.line()
        require(line.startswith("OK "), line)
        _, elapsed, *fields = line.split()
        return int(elapsed), fields

    def run(self, command):
        self.send(command)
        return self.reply()[1]

    def refused(self, command):
        self.send(command)
        require(self.line().startswith("ERR "), f"accepted {command}")

    def connect(self):
        sock = socket.create_connection(("127.0.0.1", self.port), timeout=10)
        sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        return sock

    def exchange(self, sock, owner=None):
        self.sequence += 1
        sock.sendall(struct.pack(">Q", self.sequence))
        return receive(sock, self.sequence, owner)


def receive(sock, sequence, expected):
    data = sock.recv(17, socket.MSG_WAITALL)
    require(len(data) == 17, "short reply or disconnect")
    echo, generation, tag = struct.unpack(">QQc", data)
    require(echo == sequence, "out-of-order, missing or duplicate reply")
    actual = generation, int(tag)
    require(expected is None or actual == expected, f"wrong owner {actual}, expected {expected}")
    return actual


@contextmanager
def running(a, b, *, env=None, service=None, quiet=False):
    with tempfile.TemporaryFile() as log, subprocess.Popen(
        [a, "--drive", b], bufsize=0, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        stderr=log if quiet else None, env=env,
        preexec_fn=(lambda: os.sched_setaffinity(0, service)) if service else None,
    ) as proc:
        try:
            yield Pool(proc)
        except BaseException:
            if quiet:
                log.seek(0)
                sys.stderr.write(log.read().decode(errors="replace"))
            raise
        finally:
            if proc.poll() is None:
                proc.stdin.close()
                proc.wait(timeout=45)
        require(proc.returncode == 0, "controller failed")


def lose_worker(pid):
    # Only a disposable direct worker in this test fixture. Wait for exit
    # before asking the supervisor to evaluate the interruption.
    fd = os.pidfd_open(pid)
    try:
        signal.pidfd_send_signal(fd, signal.SIGKILL)
        require(select.select([fd], [], [], 5)[0], "worker failed to stop")
    finally:
        os.close(fd)


def check(pool, barrier):
    pool.run("begin control")
    clients = [pool.connect() for _ in range(256)]
    originals = [pool.exchange(s) for s in clients]
    require(originals == [(1, 1), (2, 1)] * 128, "unbalanced initial workers")
    moved, peer = clients[::2], clients[1::2]
    pool.run("end")
    pool.run("begin rollout")
    pool.send("prepare 0 B slow")
    with barrier.accept()[0] as initializing:
        for sock, owner in zip(clients, originals):
            pool.exchange(sock, owner)
        initializing.sendall(b"!")
    _, (_, _, standby) = pool.reply()
    require(pool.run("park") == ["128"], "wrong parked count")
    # Requests queue in the kernel while the entire first worker is held.
    for i, sock in enumerate(moved):
        sock.sendall(struct.pack(">Q", 100000 + i))
    for _ in range(3):
        for sock in peer:
            pool.exchange(sock, (2, 1))
    with pool.connect() as new:
        pool.exchange(new, (2, 1))
    require(not select.select(moved, [], [], 0)[0], "parked worker answered")
    lose_worker(int(standby))
    pool.refused("release")
    pool.run("abort")
    for i, sock in enumerate(moved):
        receive(sock, 100000 + i, (1, 1))

    # Cross the next transfer with a partial request. No retransmission.
    pool.run("prepare 0 B normal")
    moved[0].sendall(struct.pack(">Q", 200000)[:3])
    pool.exchange(moved[1], (1, 1))
    require(pool.run("park") == ["128"], "changed source roster")
    pool.run("release")
    require(pool.run("phase") == ["Some(Unconfirmed)"], "missed confirmation window")
    pool.refused("abort")
    pool.refused("prepare 1 B normal")
    pool.run("stale")
    with pool.connect() as new:
        pool.exchange(new, (2, 1))
    moved[0].sendall(struct.pack(">Q", 200000)[3:])
    receive(moved[0], 200000, (4, 2))
    pool.run("recover")
    pool.refused("recover")
    owners = [(4, 2), (2, 1)]
    for sock, slot in zip(clients, [0, 1] * 128):
        pool.exchange(sock, owners[slot])
    for slot, target in [(1, "B"), (0, "A"), (1, "A")]:
        generation, _, _ = pool.run(f"prepare {slot} {target} normal")
        require(pool.run("apply") == ["128"], "incomplete transfer")
        owners[slot] = int(generation), 2 if target == "B" else 1
        for i, sock in enumerate(clients):
            pool.exchange(sock, owners[i % 2])
    require(not select.select(clients, [], [], 0)[0], "unsolicited reply")
    # A dead successor after release must not reopen A. Stop just that
    # slot and explicitly install a cold worker. Its old clients close.
    retired, _, successor = pool.run("prepare 0 B normal")
    pool.run("park")
    pool.run("release")
    lose_worker(int(successor))
    pool.refused("recover")
    pool.refused("abort")
    pool.run("stop")
    for sock in moved:
        require(sock.recv(1) == b"", "stopped owner retained a connection")
    for sock in peer:
        pool.exchange(sock, owners[1])
    slot, cold = map(int, pool.run("restart"))
    require(slot == 0 and cold > int(retired), "wrong cold slot or reused generation")
    with pool.connect() as x, pool.connect() as y:
        require({pool.exchange(x), pool.exchange(y)} == {(cold, 1), owners[1]}, "cold admission")
    pool.run("end")
    for sock in clients:
        sock.close()
    print("256 original sockets rolled and returned. Warmup, 128 live peers, new accepts, "
          "standby loss, stale reports, interrupted confirmation and cold recovery passed.")


def p99(values):
    ordered = sorted(values)
    return ordered[math.ceil(0.99 * len(ordered)) - 1]


def summarize(samples, changes, rolling):
    # Each connection gets one vote, even if another client was delayed.
    moved, peer, all_clients = [], [], []
    first = [[[], []] for _ in changes]
    for index, rows in enumerate(samples):
        slot = index % 2
        rtt = [end - start for start, end, _ in rows]
        all_clients.append(p99(rtt))
        width = len(rtt) // 4
        moved.append(p99([x for i, x in enumerate(rtt) if (i // width) % 2 == slot]))
        peer.append(p99([x for i, x in enumerate(rtt) if (i // width) % 2 != slot]))
        expected = [slot + 1]
        if rolling:
            expected.extend([3 + slot, 5 + slot])
        seen = [rows[0][2]]
        for _, _, owner in rows[1:]:
            if owner != seen[-1]:
                seen.append(owner)
        require(seen == expected, f"unexpected generation sequence {seen}")
        for i, change in enumerate(changes):
            affected = i % 2 == slot
            # On a moving client require the first reply from the new build.
            # The peer and no-change control use the first completion after Apply starts.
            sample = next(end - start for start, end, owner in rows
                          if end >= change["start"] and
                          (not (affected and rolling) or owner == i + 3))
            first[i][int(affected)].append(sample)
    for change, (healthy, replaced) in zip(changes, first):
        change["moved_first_rtt_p99_ns"] = p99(replaced)
        change["peer_first_rtt_p99_ns"] = p99(healthy)
    return {
        "client_p99_rtt_p99_ns": p99(all_clients),
        "moved_client_p99_rtt_p99_ns": p99(moved),
        "peer_client_p99_rtt_p99_ns": p99(peer),
        "max_rtt_ns": max(end - start for rows in samples for start, end, _ in rows),
    }


def exercise(pool, count, rolling, period_ms):
    rounds = 240
    period = period_ms * 1_000_000
    clients = []
    for i in range(count):
        sock = pool.connect()
        pool.exchange(sock, (i % 2 + 1, 1))
        sock.setblocking(False)
        clients.append(sock)
    samples = [[] for _ in clients]
    starts = [None] * count
    partial = [b""] * count
    changes = []
    pending = None
    completed = 0
    worst_lag = 0
    with selectors.DefaultSelector() as events:
        for i, sock in enumerate(clients):
            events.register(sock, selectors.EVENT_READ, i)
        events.register(pool.proc.stdout, selectors.EVENT_READ, None)
        pool.run("begin rollout" if rolling else "begin control")
        origin = time.monotonic_ns()
        # Stagger requests across each period. A lagging client can have at most
        # one in flight and only schedules its own next request after the reply.
        due = [(origin + i * period // count, i) for i in range(count)]
        while completed < count * rounds or pending:
            now = time.monotonic_ns()
            require(now < origin + rounds * period + 30_000_000_000, "trial timed out")
            change = len(changes)
            if change < 4 and pending is None and now >= origin + (30 + change * 60) * period:
                target = "B" if change < 2 else "A"
                pool.send(f"prepare {change % 2} {target} normal" if rolling else "phase")
                pending = "prepare"
                changes.append({"slot": change % 2, "target": target, "sent": now})
            while due and due[0][0] <= now:
                target, i = heapq.heappop(due)
                seq = (len(samples[i]) + 1) * count + i
                starts[i] = time.monotonic_ns()
                worst_lag = max(worst_lag, starts[i] - target)
                clients[i].sendall(struct.pack(">Q", seq))
            delay = max(0, due[0][0] - time.monotonic_ns()) / 1e9 if due else 1
            for key, _ in events.select(min(delay, 1)):
                i = key.data
                if i is None:
                    elapsed, fields = pool.reply()
                    current = changes[-1]
                    if pending == "prepare":
                        current["prepare_ns"] = elapsed
                        current["start"] = time.monotonic_ns()
                        pool.send("apply" if rolling else "phase")
                        pending = "apply"
                    else:
                        require(pending == "apply", "unexpected control response")
                        if rolling:
                            require(fields == [str(count // 2)], "incomplete handoff")
                        current["apply_ns"] = elapsed
                        current["done"] = time.monotonic_ns()
                        pending = None
                    continue
                require(starts[i] is not None, "unsolicited data or socket closure")
                data = clients[i].recv(17 - len(partial[i]))
                require(data, "worker disconnected")
                partial[i] += data
                if len(partial[i]) < 17:
                    continue
                end = time.monotonic_ns()
                echo, generation, tag = struct.unpack(">QQc", partial[i])
                require(echo == (len(samples[i]) + 1) * count + i, "bad sequence")
                require(tag == (b"2" if generation in (3, 4) else b"1"), "wrong build")
                samples[i].append((starts[i], end, generation))
                starts[i], partial[i] = None, b""
                completed += 1
                if len(samples[i]) < rounds:
                    heapq.heappush(due, (origin + len(samples[i]) * period + i * period // count, i))
        require(len(changes) == 4, "incomplete cycle")
        require(not events.select(0), "extra reply")
        cpu, wall, percent = pool.run("end")
    for sock in clients:
        sock.close()
    result = summarize(samples, changes, rolling)
    for change in changes:
        change["offset_ns"] = change.pop("sent") - origin
        change["complete_ns"] = change.pop("done") - origin
        del change["start"]
    return {
        "replies": completed,
        "max_send_lag_ns": worst_lag,
        "cpu_ns": int(cpu), "wall_ns": int(wall), "cpu_percent_one_core": float(percent),
        "roll_ns": changes[1]["complete_ns"] - changes[0]["offset_ns"],
        "return_ns": changes[3]["complete_ns"] - changes[2]["offset_ns"],
        "steps": changes,
        **result,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("a", type=Path)
    parser.add_argument("b", type=Path)
    parser.add_argument("--check", action="store_true", help="run interruption checks only")
    parser.add_argument("--connections", type=int, nargs="+", default=[256, 4096])
    parser.add_argument("--period-ms", type=int, default=100)
    parser.add_argument("--trials", type=int, default=3)
    parser.add_argument("--separate-cpus", action="store_true",
                        help="use two physical cores for the service and one for clients")
    args = parser.parse_args()
    builds = [p.resolve(strict=True) for p in (args.a, args.b)]
    digests = [hashlib.sha256(p.read_bytes()).hexdigest() for p in builds]
    require(digests[0] != digests[1], "need two different builds")
    if args.check:
        with tempfile.TemporaryDirectory() as tmp, socket.socket(socket.AF_UNIX) as barrier:
            name = str(Path(tmp) / "ready")
            barrier.bind(name)
            barrier.settimeout(10)
            barrier.listen(1)
            with running(*builds, env=dict(os.environ, ROLLING_BARRIER=name)) as pool:
                check(pool, barrier)
        return
    service = None
    if args.separate_cpus:
        cores = {}
        for cpu in sorted(os.sched_getaffinity(0)):
            group = Path(f"/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list")
            cores.setdefault(group.read_text().strip(), cpu)
        require(len(cores) >= 3, "reserve three physical cores first")
        a, b, client = list(cores.values())[:3]
        service = {a, b}
        os.sched_setaffinity(0, {client})
    require(args.trials > 0 and args.period_ms > 0, "positive trials and period required")
    for count in args.connections:
        require(count >= 2 and count % 2 == 0, "need an even number of clients")
        for trial in range(1, args.trials + 1):
            record = {"connections": count, "trial": trial, "period_ms": args.period_ms,
                      "separate_cpus": args.separate_cpus, "build_sha256": digests, "clock_ticks": os.sysconf("SC_CLK_TCK")}
            for mode in (["control", "rolling"] if trial % 2 else ["rolling", "control"]):
                with running(*builds, service=service, quiet=True) as pool:
                    # Per-request tuples contain no cycles. Keep cyclic collection
                    # outside the timed interval in both halves of each pair.
                    gc.collect()
                    gc.disable()
                    try:
                        record[mode] = exercise(pool, count, mode == "rolling", args.period_ms)
                    finally:
                        gc.enable()
            record["cpu_added_pp"] = round(record["rolling"]["cpu_percent_one_core"]
                                            - record["control"]["cpu_percent_one_core"], 6)
            print(json.dumps(record, separators=(",", ":")), flush=True)


if __name__ == "__main__":
    main()
