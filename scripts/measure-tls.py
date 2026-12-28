#!/usr/bin/env python3
"""Observe continuously active TLS sockets on two packaged worker builds.

Run on Linux via scripts/verify-package.sh --tls-latency. stdout is NDJSON.
Only synthetic loopback peers are used. The separate ownership test deliberately
holds a worker alive and is never used for timing.
"""

import argparse
from array import array
import contextlib
import hashlib
import heapq
import json
import math
import os
from pathlib import Path
import resource
import runpy
import secrets
import selectors
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
from time import monotonic_ns as now

fixture = runpy.run_path(str(Path(__file__).with_name("verify-tls.py")))
metrics = fixture["metrics"]
POLICY = hashlib.sha256(b"loopback/echo/1").digest()
STOP = (2**64 - 1).to_bytes(8, "big")
WARMUP = 8
ROLLBACK = {"rollback", "slow-rollback", "held-rollback"}


def quantiles(values):
    data = sorted(values)
    # Nearest rank. Never interpolate a short run's tail.
    return [data[math.ceil(len(data) * p / 100) - 1] for p in (50, 95, 99, 100)]


def default_group_size(connections):
    """Prefer small exit groups while keeping the default within 256 worker pairs."""
    return max(8, math.ceil(connections / 256))


def request_times(peers):
    """Weight every socket equally in the distribution of individual p99s."""
    for peer in peers:
        peer.rtt_ns = quantiles(peer.samples)
    return dict(
        rtt_ns=quantiles(rtt for peer in peers for rtt in peer.samples),
        socket_p99_ns=quantiles(peer.rtt_ns[2] for peer in peers),
        min_samples_per_socket=min(len(peer.samples) for peer in peers),
        worst_rtt_ns=quantiles(peer.rtt_ns[3] for peer in peers),
    )


@contextlib.contextmanager
def worker(binary, role, side, mode, number, size):
    with contextlib.ExitStack() as stack:
        host, child = socket.socketpair()
        stack.enter_context(host)
        stack.enter_context(child)
        host.settimeout(30)
        report = stack.enter_context(tempfile.TemporaryFile())
        command = [binary, role, side, mode, str(number), str(size)]
        proc = subprocess.Popen(command, stdin=child, stdout=report)
        child.close()
        try:
            host.sendall(POLICY)
            if side == "source":
                fixture["expect"](host, b"L")
            yield proc, host, report
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=5)


class DuplicateReply(ValueError):
    """An earlier sequence came back again."""


class MissingReply(ValueError):
    """A reply skipped an unanswered request."""


class Peer:
    """One verified request in flight, never redialed or retried."""

    def __init__(self, stream, group):
        self.stream = stream
        self.group = group
        self.sequence = self.confirmed = self.after = self.previous = self.spacing = 0
        self.first_after = self.first_rtt = 0
        self.samples = array("Q")
        self.rtt_ns = None
        self.phases = {}
        self.closing = False
        self.pending = b""
        self.read_waits = 0

    def send(self):
        self.sequence += 1
        packet = self.sequence.to_bytes(8, "big")
        self.start = now()
        self.stream.sendall(packet)
        self.group.sent = now()
        return self.group.sent

    def reply(self, measuring):
        # Readability may indicate only a TLS control record. Preserve any
        # partial frame across readiness events and retain the original timer.
        while len(self.pending) < 9:
            chunk = self.stream.recv(9 - len(self.pending))
            if not chunk:
                raise EOFError("short application reply")
            self.pending += chunk
        end = now()
        sequence, build = struct.unpack("!QB", self.pending)
        self.pending = b""
        if sequence < self.sequence:
            raise DuplicateReply("duplicate reply")
        if sequence > self.sequence:
            raise MissingReply("missing reply")
        if build & 128:
            if not self.group.started or self.group.mode == "baseline":
                raise ValueError("unexpected transition")
            if build != (129 if self.group.mode in ROLLBACK else 130):
                raise ValueError("wrong worker after transfer")
            self.after += 1
            if self.after == 1:
                self.first_after = end - self.group.started
                self.first_rtt = end - self.start
            # Include any wait while other receivers in this group finish.
            if self.after == 2:
                self.group.remaining -= 1
        elif build != 1 or self.after:
            raise ValueError("unexpected source response")
        if measuring:
            self.samples.append(end - self.start)
            self.spacing = max(self.spacing, end - self.previous)
        self.confirmed += 1
        self.previous = end
        return end


class Group:
    """The connections in one source process share its exit condition."""

    def __init__(self, stack, builds, role, mode, index, size):
        self.mode = mode
        self.size = self.remaining = size
        self.started = self.sent = self.silence = 0
        self.members = []
        self.grants = bytearray(b"G")
        self.jobs = {}
        self.pins = []
        for side, (path, digest) in zip(("source", "successor"), builds, strict=True):
            job = stack.enter_context(worker(path, role, side, mode, index, size))
            self.jobs[side] = job
            self.pins.extend((job[0].pid, digest, fixture["digest"](side + ".der")))

    def enroll(self, stack, context, inbound, listener):
        expected = Path("server.der" if inbound else "client.der").read_bytes()
        client = fixture["digest"]("client.der")
        server = fixture["digest"]("server.der")
        for _ in range(self.size):
            dialed = socket.create_connection(listener.getsockname(), timeout=30)
            accepted, _ = listener.accept()
            app, peer = (accepted, dialed) if inbound else (dialed, accepted)
            with app, peer:
                for sock in (app, peer):
                    sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                app.setblocking(True)
                cookie = int.from_bytes(app.getsockopt(socket.SOL_SOCKET, getattr(socket, "SO_COOKIE", 57), 8),
                                        sys.byteorder)
                for _, host, _ in self.jobs.values():
                    if socket.send_fds(host, [b"F"], [app.fileno()]) != 1:
                        raise RuntimeError("incomplete supervisor message")
                self.grants.extend(struct.pack("!32s32sQ32sI32s32sI32s32s32s", secrets.token_bytes(32),
                                               POLICY, cookie, client, *self.pins, server))
                peer.settimeout(30)
                stream = stack.enter_context(context.wrap_socket(
                    peer, server_side=not inbound, suppress_ragged_eofs=False,
                    server_hostname="localhost" if inbound else None))
                if (stream.version() != "TLSv1.3" or stream.selected_alpn_protocol() != "echo/1"
                        or stream.getpeercert(binary_form=True) != expected or stream.session_reused):
                    raise RuntimeError("unexpected peer")
                stream.sendall(bytes(8))
                fixture["expect"](stream, bytes(8) + b"\x01")
                self.members.append(Peer(stream, self))
        for _, host, _ in self.jobs.values():
            fixture["expect"](host, b"Y")

    def start(self, at):
        self.started = at
        if self.mode != "baseline":
            for _, host, _ in self.jobs.values():
                host.sendall(self.grants)

    def reconcile(self, totals):
        """Join the two local reports by enrollment order on a common Linux clock."""
        rollback = self.mode in ROLLBACK
        survivor = "source" if rollback else "successor"
        retired = "successor" if rollback else "source"
        source, target = [read_times(self.jobs[side][1], self.size)
                          for side in ("source", "successor")]
        durations = bytearray()
        for peer, left, right in zip(self.members, source, target, strict=True):
            ready = left["ready"] if rollback else right["ready"]
            if (right["ready"] if rollback else left["ready"]):
                raise RuntimeError("two registered owners")
            if not (self.started <= left["warming"] <= left["warmed"] <= left["parked"]
                    <= left["decided"] <= ready <= self.started + peer.first_after):
                raise RuntimeError("invalid handoff timeline")
            peer.phases = dict(
                setup_ns=left["warmed"] - left["warming"],
                boundary_wait_ns=left["parked"] - left["warmed"],
                pause_ns=ready - left["parked"],
                decision_ns=left["decided"] - left["parked"],
                live_replies=left["live_replies"],
            )
            if not rollback:
                peer.phases.update(exit_ns=right["exit_ns"], activate_ns=right["activate_ns"])
                if right["exit_ns"] + right["activate_ns"] > peer.phases["pause_ns"]:
                    raise RuntimeError("exit or activation outside pause")
            durations.extend(struct.pack("!Q", peer.phases["pause_ns"]))
        if self.mode.startswith(("slow", "held")):
            slow = source[-1]
            minimum = 250_000_000 if self.mode.startswith("slow") else 1
            if self.mode.startswith("held"):
                self.hold = (slow["slow_start"], slow["slow_end"])
            if not (slow["slow_start"] and slow["slow_end"] - slow["slow_start"] >= minimum
                    and slow["parked"] >= slow["slow_end"]):
                raise RuntimeError("missing slow request")
            totals["sibling_replies_during_slow"] = sum(s["during_slow"] for s in source[:-1])
            totals["resumed_siblings_during_slow"] = sum(s["resumed_during_slow"] > 0 for s in source[:-1])
            totals["commits_before_slow_reply"] = sum(
                not rollback and s["decided"] < slow["slow_end"] for s in source[:-1])
        # Reaping a worker after the traffic window is separate from waiting
        # for source exit, which B already did before it could serve.
        proc, host, _ = self.jobs[retired]
        cleanup = now()
        if proc.wait(timeout=10) != 0:
            raise RuntimeError(f"{retired} failed with {proc.returncode}")
        host.close()
        self.cleanup_ns = now() - cleanup
        self.jobs[survivor][1].sendall(durations + struct.pack("!Q", self.cleanup_ns))

    def inspect(self, role, totals):
        """Require exact path counts and the supervisor's observed durations."""
        rollback = self.mode in ROLLBACK
        if self.mode != "baseline":
            self.reconcile(totals)
        for side, (proc, _, report) in self.jobs.items():
            if proc.wait(timeout=10) != 0:
                raise RuntimeError(f"{side} failed with {proc.returncode}")
            report.seek(0)
            series = metrics["parse"](report.read().decode())
            steps = []
            errors = []
            exact = {}
            if self.mode != "baseline":
                if side == "source":
                    steps = ["preflight", "prepare", "rollback" if rollback else "commit"]
                else:
                    steps = ["accept", "stage", "await_commit"]
                    if rollback:
                        errors = ["await_commit"]
                    else:
                        steps += ["wait_for_exit", "reauthorize", "activate"]
                        exact["wait_for_exit"] = sum(p.phases["exit_ns"] for p in self.members)
                        exact["activate"] = sum(p.phases["activate_ns"] for p in self.members)
                if (side == "source") == rollback:
                    pause = "rollback_pause" if rollback else "promote_pause"
                    steps += [pause, "cleanup"]
                    exact[pause] = sum(p.phases["pause_ns"] for p in self.members)
                    exact["cleanup"] = self.cleanup_ns
            prefix = f"tls_{role}_"
            metrics["check"](series, "control_duration_nanoseconds_count",
                             {prefix + k: 1 if k == "cleanup" else self.size for k in steps})
            metrics["check"](series, "control_errors_total",
                             {prefix + k: self.size for k in errors})
            for k in steps:
                elapsed = series["control_duration_nanoseconds_sum"][prefix + k]
                if k in exact and elapsed != exact[k]:
                    raise RuntimeError(f"inconsistent {k} duration")
                totals[k + "_sum_ns"] = totals.get(k + "_sum_ns", 0) + elapsed


def read_times(host, count):
    # Enrollment order is local to a worker pair. Never export absolute
    # timestamps, operation IDs or socket identifiers as metric labels.
    fields = ("warming", "warmed", "live_replies", "parked", "decided", "ready",
              "exit_ns", "activate_ns", "slow_start", "slow_end", "during_slow",
              "resumed_during_slow")
    record = struct.Struct("!" + "Q" * len(fields))
    data = bytearray()
    needed = record.size * count
    while len(data) < needed:
        chunk = host.recv(needed - len(data))
        if not chunk:
            raise EOFError("missing worker timing report")
        data.extend(chunk)
    return [dict(zip(fields, values, strict=True)) for values in record.iter_unpack(data)]


@contextlib.contextmanager
def scheduler(binary, count, limit):
    """The packaged Rust controller issues slots and checks every outcome."""
    host, child = socket.socketpair()
    with host, child:
        host.settimeout(15)
        proc = subprocess.Popen([binary, "schedule", str(count), str(limit)], stdin=child)
        child.close()
        try:
            fixture["expect"](host, b"Y")
            yield host
            if proc.wait(timeout=10) != 0:
                raise RuntimeError("worker group schedule did not finish")
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=5)


class Window:
    """Advance free groups on the second observed reply from every member."""

    def __init__(self, groups, limit, plan, targets):
        self.groups, self.limit, self.plan, self.targets = groups, limit, plan, targets
        self.active = {}
        self.timers = []
        self.issued = self.finished = self.peak = 0
        self.held = groups[0].mode.startswith("held")
        self.durations = [0] * len(groups)

    def command(self, command, index):
        self.plan.sendall(struct.pack("!cI", command, index + 1))
        return self.plan.recv(1)

    def fill(self, *, first=False):
        while self.issued < len(self.groups):
            i = self.issued
            group = self.groups[i]
            if self.plan is not None:
                grant = self.command(b"R" if group.mode in ROLLBACK else b"P", i)
                if grant == b"W" and len(self.active) == self.limit:
                    break
                if grant != b"Y" or len(self.active) >= self.limit:
                    raise RuntimeError("invalid scheduler grant")
            elif len(self.active) == self.limit:
                break
            self.issued += 1
            self.active[group] = i
            self.peak = max(self.peak, len(self.active))
            group.start(now())
            if self.targets is not None:
                heapq.heappush(self.timers, (group.started + self.targets[i], i))
            if self.held and first:
                # Start other groups only after the held worker reports
                # actually reading its request. No sleep orders this probe.
                break

    def complete(self, group, stamp):
        i = self.active.pop(group)
        if self.plan is not None:
            outcome = b"C" if group.mode in ROLLBACK else b"A"
            if self.command(outcome, i) != b"Y":
                raise RuntimeError("scheduler refused worker report")
        self.finished += 1
        group.silence = max(group.silence, stamp - max(group.started, group.sent))
        self.durations[i] = stamp - group.started
        if self.held and self.finished == min(2, len(self.groups) - 1):
            if self.groups[0] not in self.active:
                raise RuntimeError("held worker finished prematurely")
            self.groups[0].jobs["source"][1].sendall(b"R")
        self.fill()

    def observe(self, group, stamp):
        if group in self.active and self.targets is None and group.remaining == 0:
            self.complete(group, stamp)
        while self.timers and self.timers[0][0] <= stamp:
            _, i = heapq.heappop(self.timers)
            self.complete(self.groups[i], stamp)
        return self.finished == len(self.groups)


def drive(selector, groups, targets, row, *, limit=1, plan=None):
    peers = [member for group in groups for member in group.members]
    open_peers = warming = len(peers)
    window = Window(groups, limit, plan, targets)
    if window.held:
        selector.register(groups[0].jobs["source"][1], selectors.EVENT_READ, None)
    for peer in peers:
        # There is only one small write outstanding per socket. A failed
        # send aborts this trial. Never retry a possibly partial request.
        peer.stream.setblocking(False)
        selector.register(peer.stream, selectors.EVENT_READ, peer)
        sent = peer.send()
    start = end = longest = other = 0
    # After a reply we send its successor immediately. Between that send
    # finishing and the next reply, every client has a request outstanding.
    check = now()
    while open_peers:
        events = selector.select(1)
        if now() - check > 1_000_000_000:
            check = now()
            stalled = sum(check - key.data.start > 30_000_000_000
                          for key in selector.get_map().values() if key.data is not None)
            if stalled:
                row["timeouts"] = stalled
                raise TimeoutError(f"{stalled} unresponsive clients")
        for key, _ in events:
            peer = key.data
            if peer is None:
                selector.unregister(key.fd)
                fixture["expect"](key.fileobj, b"H")
                window.fill()
                continue
            measuring = bool(start and not end)
            try:
                if peer.closing:
                    # Require close_notify and reject extra application data.
                    raw = peer.stream.unwrap()
                    selector.unregister(key.fd)
                    raw.close()
                    open_peers -= 1
                    continue
                stamp = peer.reply(measuring)
            except (ssl.SSLWantReadError, ssl.SSLWantWriteError) as exc:
                # A KeyUpdate can wake the driver before the next reply.
                # Let other peers progress instead of waiting on this one.
                interest = (selectors.EVENT_READ if isinstance(exc, ssl.SSLWantReadError)
                            else selectors.EVENT_WRITE)
                if key.events != interest:
                    selector.modify(peer.stream, interest, peer)
                if not peer.closing:
                    peer.read_waits += 1
                continue
            if key.events != selectors.EVENT_READ:
                selector.modify(peer.stream, selectors.EVENT_READ, peer)
            if measuring:
                longest = max(longest, stamp - max(sent, start))
                group = peer.group
                if group in window.active:
                    group.silence = max(group.silence, stamp - max(group.started, group.sent))
                if group is not groups[0] and groups[0] in window.active:
                    other += 1
            if peer.sequence == WARMUP:
                warming -= 1
            if end:
                peer.stream.sendall(STOP)
                peer.closing = True
                peer.start = now()
                continue
            sent = peer.send()
            if not start and not warming:
                start = now()
                window.fill(first=True)
            elif measuring and window.observe(peer.group, stamp):
                end = stamp
    if (not end or not all(p.samples and p.confirmed == p.sequence for p in peers)
            or (targets is None and any(p.after < 2 for p in peers))):
        raise RuntimeError("incomplete measurement window")
    row.update(
        window_ns=end - start, all_waiting_ns=longest,
        read_waits=sum(p.read_waits for p in peers),
        group_waiting_ns=max(g.silence for g in groups),
        other_replies_first_group=other,
        measured_replies=sum(len(p.samples) for p in peers),
        **request_times(peers),
        worst_spacing_ns=quantiles(p.spacing for p in peers),
        wave_ns=window.durations, peak_active=window.peak, max_active=limit,
    )
    if targets is None:
        row["first_after_ns"] = quantiles(p.first_after for p in peers)
        row["first_after_rtt_ns"] = quantiles(p.first_rtt for p in peers)
        # Same-process peers of the last endpoint, the one delayed in the probe.
        neighbors = groups[0].members[:-1]
        if neighbors:
            row["neighbors_first_after_ns"] = quantiles(p.first_after for p in neighbors)
    return window.durations


def check_overlap(row):
    """Check ownership during a delayed request, without an RTT target."""
    if row["sibling_replies_during_slow"] == 0:
        raise RuntimeError("The delayed request blocked its neighbors")
    if row["connections"] > row["group_size"] and row["other_replies_first_group"] == 0:
        raise RuntimeError("No other group made progress during the first transition")
    if row["mode"] == "slow-rollback":
        if row["resumed_siblings_during_slow"] == 0:
            raise RuntimeError("No neighboring request resumed after cancellation")
    elif row["commits_before_slow_reply"] or row["resumed_siblings_during_slow"]:
        raise RuntimeError("The source retired a neighbor before the delayed reply")


def trial(builds, role, count, mode, trial_id, size, per_client, targets=None, *, check_slow=False, limit=1):
    row = dict(role=role, connections=count, group_size=min(count, size), mode=mode,
               trial=trial_id)
    groups = []
    with contextlib.ExitStack() as stack:
        try:
            selector = stack.enter_context(selectors.DefaultSelector())
            inbound = role == "server"
            ctx = fixture["peer_context"](inbound)
            with socket.create_server(("127.0.0.1", 0)) as listener:
                for start in range(0, count, size):
                    choice = mode if not start else {
                        "slow": "promote", "slow-rollback": "rollback",
                        "held": "promote", "held-rollback": "promote",
                    }.get(mode, mode)
                    group = Group(stack, builds, role, choice, len(groups), min(count - start, size))
                    groups.append(group)
                    group.enroll(stack, ctx, inbound, listener)
            # No listener is left to accept a reconnect.
            control = (scheduler(builds[0][0], len(groups), limit) if targets is None
                       else contextlib.nullcontext())
            with control as plan:
                durations = drive(selector, groups, targets, row, limit=limit, plan=plan)
            if row["peak_active"] != min(limit, len(groups)):
                raise RuntimeError("unexpected peak worker count")
            for group in groups:
                group.inspect(role, row)
            peers = [member for g in groups for member in g.members]
            if mode != "baseline":
                for phase in sorted({key for p in peers for key in p.phases} - {"live_replies"}):
                    row[phase] = quantiles(p.phases[phase] for p in peers if phase in p.phases)
                row["live_replies"] = sum(p.phases["live_replies"] for p in peers)
                row["live_sockets"] = sum(p.phases["live_replies"] > 0 for p in peers)
                row["cleanup_ns"] = quantiles(g.cleanup_ns for g in groups)
            if check_slow and mode in {"slow", "slow-rollback"}:
                check_overlap(row)
            if mode.startswith("held"):
                begin, end = groups[0].hold
                completed = sum(begin <= g.started and g.started + duration <= end
                                for g, duration in zip(groups[1:], durations[1:], strict=True))
                if completed < min(2, len(groups) - 1) or row["commits_before_slow_reply"]:
                    raise RuntimeError("independent groups did not finish during hold")
                row["groups_promoted_during_hold"] = completed
                row["held_group_owner"] = "source" if mode in ROLLBACK else "successor"
            if per_client:
                for index, p in enumerate(peers):
                    print(json.dumps(dict(index=index, max_active=limit, samples=len(p.samples),
                                          rtt_ns=p.rtt_ns,
                                          first_after_ns=p.first_after or None,
                                          first_after_rtt_ns=p.first_rtt or None,
                                          spacing_ns=p.spacing, trial=trial_id, role=role,
                                          connections=count, mode=mode, **p.phases)), file=per_client)
                per_client.flush()
            # Only a complete, in-order transcript on the original sockets
            # can reach this point. Any detected error aborts the trial below.
            row.update(status="ok", groups=len(groups), verified_replies=sum(p.confirmed for p in peers),
                       timeouts=0, missing=0, duplicates=0, reconnects=0)
            print(json.dumps(row), flush=True)
            return durations
        except Exception as exc:
            # Incomplete runs never contribute zeros to a successful sample.
            row.update(status="incomplete", failure=type(exc).__name__,
                       enrolled=sum(len(g.members) for g in groups))
            # Only the selector can count stalled clients. A subprocess or
            # control-socket timeout gives no such count.
            if isinstance(exc, DuplicateReply):
                row["duplicates"] = 1
            elif isinstance(exc, MissingReply):
                row["missing"] = 1
            print(json.dumps(row), flush=True)
            raise


def main(args):
    builds = [(p.resolve(strict=True), fixture["digest"](p)) for p in args.workers]
    if builds[0][1] == builds[1][1]:
        raise RuntimeError("the builds must differ")
    if args.group_size is None:
        args.group_size = default_group_size(max(args.connections))
    if not (len(set(args.max_active)) == len(args.max_active)
            and all(1 <= n <= 4096 for n in args.max_active)
            and 1 <= args.group_size <= 128 and 1 <= args.trials <= 100
            and all(1 <= n <= 4096 for n in args.connections)):
        raise ValueError("invalid workload")
    if args.check_slow and min(args.group_size, max(args.connections)) < 2:
        raise ValueError("The slow check needs at least two connections on one source")
    if args.check_groups and (max(args.max_active) < 2 or max(args.connections) <= args.group_size):
        raise ValueError("the group probe requires two slots and at least two worker groups")
    if args.per_client and not args.per_client.is_absolute():
        raise ValueError("use an absolute --per-client path outside the temporary package directory")
    soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
    needed = max(args.connections) + 6 * math.ceil(max(args.connections) / args.group_size) + 64
    if soft < needed:
        resource.setrlimit(resource.RLIMIT_NOFILE, (needed, hard))
    os.umask(0o077)
    output = args.per_client.open("x") if args.per_client else contextlib.nullcontext()
    with output as per_client:
        for limit in args.max_active:
            measure(args, builds, limit, per_client)


def measure(args, builds, limit, per_client):
    """Keep both executables fixed and enroll new connections for each limit."""
    print(json.dumps(dict(worker_sha256=[digest.hex() for _, digest in builds],
                          openssl=ssl.OPENSSL_VERSION, python=sys.version.split()[0],
                          available_cpus=len(os.sched_getaffinity(0)),
                          nofile=resource.getrlimit(resource.RLIMIT_NOFILE)[0],
                          warmups=WARMUP, clock="CLOCK_MONOTONIC", schema=4, max_active=limit)), flush=True)
    with tempfile.TemporaryDirectory() as directory, contextlib.chdir(directory):
        fixture["identities"]()
        for count in args.connections:
            for role in args.roles:
                for index in range(1, args.trials + 1):
                    def run(mode, targets=None):
                        return trial(builds, role, count, mode, index, args.group_size,
                                     per_client, targets, check_slow=args.check_slow, limit=limit)
                    # Match the baseline duration to each real promotion wave.
                    schedule = run("promote")
                    run("baseline", schedule)
                    run("rollback")
                    if index == 1 and (count == 256 or (args.check_slow and count > 1)):
                        run("slow")
                        run("slow-rollback")
                    if index == 1 and args.check_groups and limit > 1 and count > args.group_size:
                        run("held")
                        run("held-rollback")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("use Python with assertions enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("workers", nargs=2, type=Path)
    parser.add_argument("--connections", nargs="+", type=int, default=[1, 256])
    parser.add_argument("--group-size", type=int,
                        help="sockets sharing one exit (default 8, raised to cap the run at 256 pairs)")
    parser.add_argument("--max-active", nargs="+", type=int, default=[1],
                        help="one or more limits on simultaneous worker group transfers (default 1)")
    parser.add_argument("--check-groups", action="store_true",
                        help="hold one group until independent groups promote on the same connections")
    parser.add_argument("--trials", type=int, default=3)
    parser.add_argument("--roles", choices=("server", "client"), nargs="+", default=["server", "client"])
    parser.add_argument("--per-client", type=Path, help="new private file for individual distributions")
    parser.add_argument("--check-slow", action="store_true",
                        help="check progress around one delayed request at each multi-socket load")
    main(parser.parse_args())
