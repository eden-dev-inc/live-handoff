"""Match instrumented consumer decisions to the plain applications and live reports."""

from collections import Counter, defaultdict
from pathlib import Path
import json
import re
import subprocess
import sys


def decision(app, transcript):
    """Ignore only run-specific values already checked by the clients."""
    if app in {"server", "proxy"}:
        transcript = re.sub(r" \| sockets .*? \| build ", " | build ", transcript)
        return transcript.partition(" | final exchange ")[0]
    if app == "cache":
        return re.sub(r"expiry_ms=\d+", "expiry_ms=*", transcript)
    if app == "policies":
        return transcript.partition(" | gate closed ")[0]
    if app == "measure":
        return re.findall(r"^(.+ round trips) \| median", transcript, re.M)
    return transcript


def parse(exposition):
    """Read the fixed exported series, including zero samples and cumulative buckets."""
    series = defaultdict(dict)
    buckets = defaultdict(list)
    pattern = re.compile(
        r'live_handoff_([a-z_]+)(?:\{(?:handler|selection|transition|reason|step|policy|outcome|shape|event|health|window)'
        r'="([a-z_]+)"(?:,le="(\d+|\+Inf)")?\})? (\d+)'
    )
    for line in exposition.splitlines():
        if line.startswith("#"):
            continue
        match = pattern.fullmatch(line)
        assert match, line
        name, label, bound, count = match.groups()
        if bound:
            assert name.endswith("_bucket")
            buckets[name.removesuffix("_bucket"), label].append((bound, int(count)))
        else:
            assert label not in series[name], line
            series[name][label] = int(count)
    for (name, label), samples in buckets.items():
        assert samples[-1] == ("+Inf", series[name + "_count"][label])
        values = [n for _, n in samples]
        assert values == sorted(values)
    return series


def check(series, name, expected):
    actual = {k: v for k, v in series[name].items() if v}
    assert actual == dict(Counter(expected)), (name, actual, expected)


def rollout(mode, replies, log, source, steps, errors):
    handlers = Counter(h.lower() for h in re.findall(r"handler=(Source|Candidate)", replies))
    steps.update(start_rollout=1, register=2, preview=1, advance=1)
    selection = {"canary": "canary", "expire": "canary", "rollback": "group"}.get(mode, "blue_green")
    transitions = []
    refusals = []
    failures = []
    if mode in {"promote", "expire", "rollback"}:
        steps["pause"] += 1
        transitions.append("manual_pause")
    if mode == "promote":
        # The successor sends the sixth reply after source admission closes.
        handlers["candidate"] -= 1
        steps.update(advance=1, seal=1, promote=1, confirm_rollout=2)
        transitions.extend(["sealed", "promoting", "unconfirmed", "promoted"])
        refusals.append("phase")
    elif mode == "expire":
        transitions.append("expired")
    else:
        if mode == "cancel":
            # One extra request started but the client never sent its delimiter.
            handlers["candidate"] += 1
            refusals.append("disconnected")
        if mode in {"fail", "cancel"}:
            failures.append("candidate")
            steps["advance"] += 1
            errors.append("advance")
            transitions.append("error_pause")
            refusals.append("health")
        steps["rollback"] += 1
        transitions.append("rollback")
    check(source, "requests_started_total", handlers)
    check(source, "requests_total", handlers)
    check(source, "members_removed_total", ["left", "cancelled" if mode == "cancel" else "left"])
    if mode in {"fail", "cancel"}:
        check(source, "health_changes_total", ["error_limit"])
    if mode == "promote":
        check(source, "health_changes_total", ["healthy", "warming_up", "healthy"])
    check(source, "request_duration_nanoseconds_count", handlers)
    check(source, "failures_total", failures)
    check(source, "cancellations_total", failures if mode == "cancel" else [])
    check(source, "waves_total", [selection] * (2 if mode == "promote" else 1))
    check(source, "transitions_total", transitions)
    check(source, "refusals_total", refusals)
    totals = re.search(r"^rollout_ns source=(\d+) candidate=(\d+)$", log, re.M)
    assert totals
    durations = source["request_duration_nanoseconds_sum"]
    assert [durations["source"], durations["candidate"]] == list(map(int, totals.groups()))
    if mode == "canary":
        timings = dict(re.findall(r"(\w+)=(\d+)", re.search(r"^canary_ns .+$", log, re.M)[0]))
        for step in ("advance", "rollback"):
            inner = source["control_duration_nanoseconds_sum"][step]
            assert 0 <= inner <= int(timings[step])
        print("Canary client and host ns", timings)
        print("Canary controller ns", {s: source["control_duration_nanoseconds_sum"][s]
                                      for s in ("advance", "rollback")})
    print("  Handler requests", dict(handlers), "total ns", durations)


def transfer(app, mode, log, source, successor, steps, errors):
    cache = app == "cache"
    prepare, commit, receive = (("prepare_cache", "commit_cache", "receive_cache")
                                if cache else ("prepare", "commit", "receive"))
    steps.update([prepare, "start_transport"])
    opened = mode != "refuse" or cache
    if opened:
        steps["quiesce"] += 1
        if mode != "timeout":
            steps.update(["stage", "await_ready"])
    if cache:
        steps.update(["connect_cache", "stage_cache"])
    if mode == "refuse":
        errors.append("await_ready" if cache else "start_transport")
    if mode == "timeout":
        errors.append("quiesce")
    committed = mode not in {"abort", "refuse", "timeout"}
    activated = committed and mode != "abandon"
    if committed:
        steps.update([commit, "confirm_transfer"])
        if cache:
            steps["record_cache"] += 1
    elif cache:
        steps["restore_cache"] += 1
    if mode in {"refuse", "timeout"}:
        errors.append(prepare)
    if mode in {"interrupt", "abandon"}:
        errors.append("confirm_transfer")

    receiving = [receive]
    workers = []
    if cache:
        receiving.append("import_cache")
        if activated:
            receiving.append("activate_cache")
        check(successor, "cache_abandoned_total", ["server"] if mode == "abandon" else [])
        steps["resume"] += 1
    if app in {"server", "proxy"}:
        steps["checkpoint"] += 1 if app == "server" else 2
        restore = "take_unread" if app == "server" else "flush_pending"
        if committed:
            receiving.append(restore)
        else:
            steps.update(["resume", restore])
    if app in {"server", "proxy", "cache"} and not committed:
        workers.extend(["resumed", "finished"])
    if app == "policies":
        workers.extend({"timeout": ["finished"], "drain": [], "stragglers": ["parked"],
                        "recycle": ["parked", "parked"]}[mode])
    if app == "measure":
        workers.append("parked")
        check(successor, "admissions_total", ["server"])
        check(successor, "workers_total", ["finished"])
    check(source, "workers_total", workers)

    report = re.search(
        r"^gate_ns (\d+) owner=(\w+) handed_off=(\d+) drained=(\d+) recycled=(\d+) unresolved=(\d+)$",
        log, re.M,
    )
    assert report
    ns, owner, handed_off, drained, recycled, unresolved = report.groups()
    unconfirmed = mode in {"interrupt", "abandon"}
    expected_owner = "Unconfirmed" if unconfirmed else "Successor" if activated else "Source"
    assert owner == expected_owner and int(unresolved) == int(unconfirmed)
    outcomes = {"handed_off": int(handed_off), "drained": int(drained), "recycled": int(recycled)}
    check(source, "connections_total", {k: v for k, v in outcomes.items() if v})
    assert source["aborts_total"][None] == int(mode == "abort")
    policy = ("recycle" if mode == "recycle" else "drain") if app == "policies" else "handoff"
    gate = []
    if opened:
        if policy == "drain":
            gate.append("draining")
            if mode in {"timeout", "stragglers"}:
                gate.append("drain_timeout")
        if policy != "drain" or mode == "stragglers":
            gate.append("parking")
        gate.append("unconfirmed" if committed else "reopened")
        if committed and not unconfirmed:
            gate.append("confirmed")
    check(source, "gate_events_total", gate)
    check(source, "gate_duration_nanoseconds_count", [policy] if opened else [])
    assert source["gate_duration_nanoseconds_sum"][policy] == int(ns)

    shape = {"policies": "listener", "proxy": "proxy"}.get(app, "server")
    admitted = ["server", "server"] if app == "policies" else [shape]
    check(source, "admissions_total", admitted)
    check(source, "admission_errors_total", ["server"] if mode == "recycle" else [])
    check(successor, "activations_total", [shape] if activated else [])
    check(successor, "reply_errors_total", [shape] if mode == "interrupt" else [])
    check(successor, "control_errors_total", [] if committed else [receive])
    check(successor, "control_duration_nanoseconds_count", receiving)
    print("  Gate ns", ns, "owner", owner, "outcomes", outcomes)


# Each row identifies the exact contribution made by one structured record.
# A cancellation is also a failure and a completion. A failed reply still
# activates the successor. These subsets must not create extra dispatches.
EVENTS = {
    "LH100": ("step", "control_duration_nanoseconds"),
    "LH101": ("step", "control_duration_nanoseconds", "control_errors_total"),
    "LH110": ("selection", "waves_total"),
    "LH111": ("transition", "transitions_total"),
    "LH112": ("reason", "refusals_total"),
    "LH113": ("health", "health_changes_total"),
    "LH114": ("reason", "members_removed_total"),
    "LH120": ("handler", "requests_started_total"),
    "LH121": ("handler", "request_duration_nanoseconds", "requests_total"),
    "LH122": ("handler", "request_duration_nanoseconds", "requests_total", "failures_total"),
    "LH123": ("handler", "request_duration_nanoseconds", "requests_total", "failures_total",
              "cancellations_total"),
    "LH130": ("shape", "admissions_total"),
    "LH131": ("shape", "admission_errors_total"),
    "LH132": ("event", "workers_total"),
    "LH133": ("outcome", "connections_total"),
    "LH140": ("event", "gate_events_total"),
    "LH141": ("policy", "gate_duration_nanoseconds"),
    "LH142": (None, "aborts_total"),
    "LH143": ("shape", "activations_total"),
    "LH144": ("shape", "activations_total", "reply_errors_total"),
    "LH150": ("shape", "cache_abandoned_total"),
}
CODES = Counter()


def verify_logs(series, body):
    """Match the two independent host outputs after producers have stopped."""
    observed = Counter()
    events = []
    for line in body.splitlines():
        row = json.loads(line)
        code = row["code"]
        dimension, *metrics = EVENTS[code]
        fields = {"ts", "level", "audience", "feature", "code", "count", "observed_ns", "msg"}
        if dimension:
            fields.add(dimension)
        assert row["audience"] == "INTERNAL" and row["feature"] == "live_handoff"
        assert row["level"] in {"DEBUG", "INFO", "WARN", "ERROR"}
        assert type(row["observed_ns"]) is int and row["observed_ns"] >= 0
        assert type(row["count"]) is int and row["count"] >= (0 if code == "LH160" else 1)
        value = row.get(dimension)
        events.append((code, value))
        if code == "LH160":
            fields.add("elapsed_ns")
            assert type(row["elapsed_ns"]) is int and row["elapsed_ns"] > 0
            observed["cpu_window_nanoseconds_total", value] += row["elapsed_ns"]
        for metric in metrics:
            if metric.endswith("_nanoseconds"):
                fields.add("elapsed_ns")
                assert type(row["elapsed_ns"]) is int and row["elapsed_ns"] >= 0
                observed[metric + "_sum", value] += row["elapsed_ns"]
                metric += "_count"
            observed[metric, value] += row["count"]
        assert set(row) == fields, row
        CODES[code] += 1

    # No gaps, no double count, no rejected log events in these sized queues.
    exported = Counter({(name, k): v for name, values in series.items() for k, v in values.items()})
    assert observed == exported, (observed - exported, exported - observed)
    assert observed, "empty logging run"
    return events


def verify_source_order(mode, events):
    """Check the single-controller examples described in the logging guide."""
    if mode in {"fail", "cancel"}:
        expected = [("LH113", "error_limit"), ("LH111", "error_pause")]
        if mode == "cancel":
            expected.extend([("LH114", "cancelled"), ("LH123", "candidate")])
        else:
            expected.append(("LH122", "candidate"))
        expected.extend([("LH112", "health"), ("LH111", "rollback"), ("LH121", "source")])
    elif mode == "recycle":
        expected = [("LH133", "recycled"), ("LH140", "confirmed"), ("LH131", "server")]
    else:
        return
    remaining = iter(events)
    for entry in expected:
        assert entry in remaining, (mode, entry, events)


def log_blocks(stderr):
    """Reject early writes, duplicate output and incomplete groups."""
    block = re.compile(r"^# LOGS (\w+)\n(.*?)^# DONE \1$", re.M | re.S)
    remaining = block.sub("", stderr)
    assert not re.search(r"^[ \t]*(?:\{|# (?:LOGS|DONE)\b)", remaining, re.M), remaining[:240]
    return block.findall(stderr)


def group_schedule(transcript, steps, errors):
    """Match the observed plan, including a full poll and a refused restore."""
    assert transcript == (
        "pending Unconfirmed restore Err(Phase)\n"
        "ready Activated cancel Restored pending Stopped\n"
    )
    events = [
        ("LH100", "group_plan"), ("LH100", "group_start"), ("LH100", "group_start"),
        ("LH100", "group_commit"), ("LH100", "group_unconfirmed"), ("LH101", "group_restored"),
        ("LH100", "group_commit"), ("LH100", "group_activated"), ("LH100", "group_start"),
        ("LH100", "group_restored"), ("LH100", "group_stopped"),
    ]
    steps.update(step for _, step in events)
    errors.extend(step for code, step in events if code == "LH101")
    return events


def verify(app, mode, logging):
    case = mode if app == "rollout" else app if app in {"measure", "groups"} else f"{app}-{mode}"
    print("Compare", app, mode, flush=True)
    baseline = Path(case + ".out").read_text()
    plain = Path(case + ".err").read_text()
    assert "live_handoff_" not in plain and not log_blocks(plain) and '"code":"LH' not in plain
    paths = [Path(f"cache-{s}/target/release/cache-{s}" if app == "cache"
                  else f"{s}/target/release/examples/{app}").resolve() for s in ("a", "b")]
    args = [] if app == "measure" else [mode]
    command = [paths[0]] if app == "groups" else [paths[0], *args, paths[1]]
    run = subprocess.run(["timeout", "60s", *command], text=True, capture_output=True)
    if run.returncode:
        raise SystemExit(f"{case} exited with {run.returncode}\n{run.stderr[-2000:]}")
    assert decision(app, run.stdout) == decision(app, baseline), (baseline, run.stdout)
    groups = re.findall(r"^# BEGIN (\w+)\n(.*?)^# END \1$", run.stderr, re.M | re.S)
    roles = {role: parse(body) for role, body in groups}
    transferring = app not in {"rollout", "groups"} or mode == "promote"
    assert len(groups) == len(roles) == 1 + int(transferring)
    source = roles["source"]
    steps, errors = Counter(), []
    if app == "groups":
        expected = group_schedule(run.stdout, steps, errors)
    if app == "rollout":
        rollout(mode, run.stdout, run.stderr, source, steps, errors)
    if transferring:
        transfer(app, mode, run.stderr, source, roles["successor"], steps, errors)
    check(source, "control_duration_nanoseconds_count", steps)
    check(source, "control_errors_total", errors)
    logs = log_blocks(run.stderr)
    if logging:
        assert len(logs) == len(roles) and {role for role, _ in logs} == set(roles)
        for role, body in logs:
            events = verify_logs(roles[role], body)
            if app == "groups":
                assert events == expected, events
            if role == "source":
                verify_source_order(mode, events)
    else:
        assert not logs and '"code":"LH' not in run.stderr


def rolling():
    # The rolling fixture reports CPU time as a count of nanoseconds, possibly
    # zero in a short interval. Its elapsed time must still be positive.
    EVENTS["LH160"] = ("window", "cpu_nanoseconds_total")
    baseline = None
    for profile in ("plain", "telemetry", "logging"):
        run = subprocess.run([sys.executable, "-IB", Path(__file__).with_name("measure-rolling.py"),
                              f"a/rolling-{profile}", "b/rolling-plain", "--check"],
                             capture_output=True, text=True, timeout=90)
        assert run.returncode == 0, run.stderr[-2500:]
        if profile == "plain":
            assert not run.stderr and "256 original sockets" in run.stdout
            baseline = run.stdout
            print(baseline, end="")
            continue
        assert run.stdout == baseline
        [metrics] = re.findall(r"^# BEGIN pool\n(.*?)^# END pool$", run.stderr, re.M | re.S)
        pool = parse(metrics)
        check(pool, "control_duration_nanoseconds_count",
              dict(pool_start=3, pool_prepare=7, pool_park=6, pool_release=6,
                   pool_recover=11, pool_abort=3, pool_stop=7))
        check(pool, "control_errors_total",
              dict(pool_prepare=1, pool_release=1, pool_recover=7, pool_abort=2, pool_stop=6))
        for window in ("baseline", "rollout"):
            assert pool["cpu_window_nanoseconds_total"][window] > 0
            assert pool["cpu_nanoseconds_total"][window] >= 0
        logs = log_blocks(run.stderr)
        if profile == "logging":
            [(role, body)] = logs
            assert role == "pool"
            verify_logs(pool, body)
            assert CODES["LH160"] == 2
        else:
            assert not logs
    print("Rolling decisions, CPU counters and structured events matched")


def managed():
    """One signed B image, three scenarios and three host observation profiles."""
    for mode in ("", "--revoke", "--peers"):
        args = ["b/managed", "staging", "public.key", "signature"]
        if mode:
            args.append(mode)
        baseline = subprocess.run(["a/managed", *args], capture_output=True, text=True,
                                  check=True, timeout=30)
        assert not baseline.stderr, baseline.stderr
        if mode == "--peers":
            replies = baseline.stdout.splitlines()
            assert len(replies) == 513, len(replies)
            for index, reply in enumerate(replies[:-1]):
                tag = 3 + index // 8 if index < 256 else 40
                build = 2 if index < 256 and index % 8 == 0 else 1
                assert reply == f"request={tag} build={build} failed=0", (index, reply)
            print(replies[-1], flush=True)
            requests = Counter(source=480, candidate=32)
            attempts = dict(manage_upload=3, manage_prepare=1, manage_advance=1,
                            manage_inspect=5, manage_rollback=1)
            errors = dict(manage_upload=2)
        else:
            print(baseline.stdout, end="", flush=True)
            revoke = mode == "--revoke"
            requests = Counter(source=2 + int(revoke), candidate=4)
            attempts = dict(manage_upload=4, manage_prepare=2, manage_advance=6,
                            manage_inspect=5 if revoke else 6, manage_pause=1,
                            manage_rollback=1 if revoke else 2, manage_promote=1)
            errors = dict(manage_upload=2, manage_advance=3)
            if revoke:
                errors.update(manage_promote=1)
            else:
                attempts.update(manage_confirm=2)
                errors.update(manage_confirm=1, manage_rollback=1)
        for profile in ("telemetry", "logging"):
            run = subprocess.run([f"a/managed-{profile}", *args], capture_output=True,
                                 text=True, check=True, timeout=30)
            assert run.stdout == baseline.stdout, (run.stdout, baseline.stdout)
            [metrics] = re.findall(r"^# BEGIN source\n(.*?)^# END source$", run.stderr, re.M | re.S)
            source = parse(metrics)
            check(source, "requests_total", requests)
            for name, wanted in (("control_duration_nanoseconds_count", attempts),
                                 ("control_errors_total", errors)):
                actual = {k: v for k, v in source[name].items() if k.startswith("manage_") and v}
                assert actual == wanted, (name, actual, wanted)
            logs = log_blocks(run.stderr)
            if profile == "logging":
                [(role, body)] = logs
                assert role == "source"
                verify_logs(source, body)
            else:
                assert not logs
    print("Managed decisions matched telemetry and structured events")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("The verifier requires Python assertions")
    if sys.argv[1:] == ["rolling"]:
        rolling()
        sys.exit(0)
    if sys.argv[1:] == ["managed"]:
        managed()
        sys.exit(0)
    if sys.argv[1:] not in (["telemetry"], ["logging"]):
        raise SystemExit("Select telemetry or logging")
    logging = sys.argv[1] == "logging"
    total = 0
    for program, scenarios in {
        "rollout": ["canary", "promote", "rollback", "expire", "fail", "cancel"],
        "server": ["handoff", "refuse", "abort"],
        "proxy": ["handoff", "refuse", "abort"],
        "policies": ["drain", "timeout", "stragglers", "recycle"],
        "measure": ["echo"],
        "groups": ["reconcile"],
        "cache": ["handoff", "interrupt", "abandon", "abort", "refuse"],
    }.items():
        for scenario in scenarios:
            verify(program, scenario, logging)
            total += 1
    print(f"{sys.argv[1]} matched all {total} application decisions and their exported measurements")
    if logging:
        assert set(CODES) == set(EVENTS), CODES
        print("Eden Logger records reconciled", sum(CODES.values()), dict(sorted(CODES.items())))
