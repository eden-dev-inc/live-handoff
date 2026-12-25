//! Loopback tests using the test executable as a real cooperating service.

use live_handoff::{
    Action, Activation, Connections, Endpoint, Flow, Halves, MAX_BUFFER, Operation, Owner,
    Progress, Shape, Upgrade,
};
use rustix::net::sockopt;
use std::env;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

const OP: Operation = Operation { id: 7, profile: 13 };
const LIMIT: Duration = Duration::from_secs(6);
const ROLE: &str = "LIVE_HANDOFF_TEST_CHILD";

fn stream() -> io::Result<(TcpStream, TcpStream)> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let a = TcpStream::connect(listener.local_addr()?)?;
    let b = listener.accept()?.0;
    for s in [&a, &b] {
        s.set_read_timeout(Some(LIMIT))?;
        s.set_write_timeout(Some(LIMIT))?;
    }
    Ok((a, b))
}

fn child(role: &str) -> io::Result<Command> {
    let mut cmd = Command::new(env::current_exe()?);
    cmd.args(["--exact", "successor", "--nocapture"])
        .env(ROLE, role)
        .stdout(Stdio::null());
    Ok(cmd)
}

#[test]
fn successor() -> io::Result<()> {
    let Ok(role) = env::var(ROLE) else {
        return Ok(());
    };
    let profile = if role == "incompatible" {
        OP.profile + 1
    } else {
        OP.profile
    };
    let shape = match role.as_str() {
        "proxy" => Shape::Proxy,
        "listener" => Shape::Listener,
        _ => Shape::Server,
    };
    let active = match Activation::receive(profile, shape, LIMIT) {
        Ok(a) => a,
        Err(_)
            if matches!(
                role.as_str(),
                "incompatible" | "abort" | "proxy" | "listener" | "refuse"
            ) =>
        {
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    assert_eq!(active.operation, OP);
    let Some(Flow::Server(mut endpoint)) = active.flow else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    assert_eq!(role, "send");
    endpoint.flush_pending()?;
    assert!(endpoint.progress.pending().is_empty());
    endpoint.stream.shutdown(Shutdown::Write)
}

#[test]
fn checkpoint_rejects_ambiguous_or_impossible_progress() -> io::Result<()> {
    let open = Halves::default();
    assert!(Progress::record(b"", b"one", None, open).is_err());
    assert!(Progress::record(b"", b"one", Some(4), open).is_err());
    let debug = format!("{:?}", Progress::record(b"Z", b"Q", Some(0), open)?);
    assert!(!debug.contains("[90]") && !debug.contains("[81]"));
    let closed = Halves {
        read_eof: false,
        write_closed: true,
    };
    assert!(Progress::record(b"", b"one", Some(1), closed).is_err());
    let large = vec![0; MAX_BUFFER + 1];
    assert!(Progress::record(&large, b"", Some(0), open).is_err());
    assert!(Progress::record(b"", &large, Some(0), open).is_err());
    let mut exact = Progress::record(&large[1..], &large, Some(1), open)?;
    assert_eq!(exact.pending().len(), MAX_BUFFER);
    assert_eq!(exact.take_unread().len(), MAX_BUFFER);
    assert!(exact.unread().is_empty());
    Ok(())
}

#[test]
fn refusing_or_aborting_preserves_the_original_stream() -> io::Result<()> {
    for mode in ["incompatible", "proxy", "abort", "drop"] {
        let (server, mut client) = stream()?;
        #[cfg(feature = "telemetry")]
        let metrics = test_metrics();
        #[cfg(feature = "telemetry")]
        let mut upgrade = metrics.upgrade(Connections::handoff());
        #[cfg(not(feature = "telemetry"))]
        let mut upgrade = Upgrade::new(Connections::handoff());
        upgrade.stage(Flow::server(server))?;
        let cmd = child(if mode == "drop" { "abort" } else { mode })?;
        match upgrade.prepare(cmd, OP, LIMIT) {
            Ok(stage) if mode == "abort" => stage.abort(),
            Ok(stage) if mode == "drop" => drop(stage),
            Err(_) if mode == "proxy" || mode == "incompatible" => {}
            _ => return Err(io::Error::other("unexpected prepare outcome")),
        }
        assert_eq!(upgrade.status().owner, Owner::Source);
        assert_eq!(upgrade.status().active, 1);
        assert!(
            upgrade.prepare(child("refuse")?, OP, LIMIT).is_err(),
            "operation ID must be fresh"
        );
        let mut guard = upgrade.resume().pop().ok_or(io::ErrorKind::NotConnected)?;
        let Flow::Server(a) = guard.flow() else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        a.stream.write_all(b"still A")?;
        guard.finish();
        let mut bytes = Vec::new();
        client.read_to_end(&mut bytes)?;
        assert_eq!(bytes, b"still A");
        assert_eq!(upgrade.status().active, 0);
        #[cfg(feature = "telemetry")]
        {
            let mut output = String::new();
            metrics.export_prometheus(&mut output);
            let aborts = u8::from(matches!(mode, "abort" | "drop"));
            assert!(output.contains(&format!("live_handoff_aborts_total {aborts}\n")));
            assert!(output.contains(&format!(
                "live_handoff_control_errors_total{{step=\"prepare\"}} {}\n",
                2 - aborts
            )));
        }
    }
    Ok(())
}

#[cfg(feature = "telemetry")]
fn test_metrics() -> live_handoff::telemetry::Telemetry {
    use live_handoff::telemetry::{Telemetry, fast_telemetry::Runtime};
    Telemetry::register(&Runtime::new(Default::default()))
}

#[test]
fn wrong_pair_and_extra_flows_cannot_be_silently_recycled() -> io::Result<()> {
    for duplicate in [false, true] {
        let (server, mut client) = stream()?;
        let other = server.try_clone()?;
        #[cfg(feature = "telemetry")]
        let metrics = test_metrics();
        #[cfg(feature = "telemetry")]
        let mut u = metrics.upgrade(Connections::handoff());
        #[cfg(not(feature = "telemetry"))]
        let mut u = Upgrade::new(Connections::handoff());
        if duplicate {
            u.stage(Flow::proxy(server, other))?;
        } else {
            u.stage(Flow::server(server))?;
            u.stage(Flow::server(other))?;
        }
        assert!(u.prepare(child("proxy")?, OP, LIMIT).is_err());
        assert_eq!(u.status().recycled, 0);
        #[cfg(feature = "telemetry")]
        {
            // Gate timing starts before validating the number of flows.
            let mut output = String::new();
            metrics.export_prometheus(&mut output);
            assert!(
                output.contains(
                    "live_handoff_gate_duration_nanoseconds_count{policy=\"handoff\"} 1\n"
                )
            );
            assert!(output.contains(&format!(
                "live_handoff_gate_duration_nanoseconds_sum{{policy=\"handoff\"}} {}\n",
                u.status().elapsed.as_nanos()
            )));
            // Only the duplicate proxy entered Park before staging failed.
            // Refusing two separate flows never closed admission.
            for event in ["parking", "reopened"] {
                assert!(output.contains(&format!(
                    "live_handoff_gate_events_total{{event=\"{event}\"}} {}\n",
                    u8::from(duplicate)
                )));
            }
        }
        let mut all = u.resume();
        assert_eq!(all.len(), if duplicate { 1 } else { 2 });
        let app = match all[0].flow() {
            Flow::Server(a) | Flow::Proxy { client: a, .. } => a,
        };
        app.stream.write_all(b"A")?;
        drop(all);
        let mut data = Vec::new();
        client.read_to_end(&mut data)?;
        assert_eq!(data, b"A");
    }
    Ok(())
}

#[test]
fn no_forced_close_if_a_writer_never_stops() -> io::Result<()> {
    let (server, mut client) = stream()?;
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let mut u = Upgrade::new(Connections::recycle_all()).with_listener(listener);
    let mut working = u.track(Flow::server(server))?;
    assert!(
        u.prepare(child("listener")?, OP, Duration::from_millis(180))
            .is_err()
    );
    assert_eq!(working.action(), Action::Serve);
    assert_eq!(u.status().recycled, 0);
    let Flow::Server(app) = working.flow() else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    app.stream.write_all(b"s")?;
    let mut b = [0];
    client.read_exact(&mut b)?;
    assert_eq!(b, *b"s");
    Ok(())
}

#[test]
fn missing_worker_is_not_counted_as_a_drain() -> io::Result<()> {
    let (server, _client) = stream()?;
    let policy = Connections::drain(Duration::from_secs(3));
    #[cfg(feature = "telemetry")]
    let metrics = test_metrics();
    #[cfg(feature = "telemetry")]
    let controller = metrics.upgrade(policy);
    #[cfg(not(feature = "telemetry"))]
    let controller = Upgrade::new(policy);
    let mut u = controller.with_listener(TcpListener::bind(("127.0.0.1", 0))?);
    let worker = u.track(Flow::server(server))?;
    let t = thread::spawn(move || {
        assert_eq!(worker.wait_for_change(Action::Serve, LIMIT), Action::Drain);
        drop(worker);
    });
    assert!(u.prepare(child("listener")?, OP, LIMIT).is_err());
    t.join().map_err(|_| io::Error::other("worker failed"))?;
    let report = u.status();
    assert_eq!(
        (report.owner, report.unresolved, report.drained),
        (Owner::Source, 1, 0)
    );
    #[cfg(feature = "telemetry")]
    {
        let mut output = String::new();
        metrics.export_prometheus(&mut output);
        assert!(output.contains("live_handoff_connections_total{outcome=\"lost_worker\"} 1\n"));
        assert!(output.contains("live_handoff_connections_total{outcome=\"drained\"} 0\n"));
    }
    Ok(())
}

#[test]
fn short_kernel_write_and_lost_command_reply() -> io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    // Bound the initial receive window before the TCP handshake, even when
    // the host has a large loopback MTU or automatic buffer sizing.
    sockopt::set_socket_recv_buffer_size(&listener, 4096)?;
    let mut server = TcpStream::connect(listener.local_addr()?)?;
    let mut client = listener.accept()?.0;
    client.set_read_timeout(Some(LIMIT))?;
    server.set_write_timeout(Some(LIMIT))?;
    sockopt::set_socket_send_buffer_size(&server, 4096)?;
    server.set_nonblocking(true)?;
    let payload: Vec<_> = (0..MAX_BUFFER).map(|n| (n % 251) as u8).collect();
    let accepted = server.write(&payload)?;
    assert!(
        accepted > 0 && accepted < payload.len(),
        "expected a real short write, got {accepted}"
    );
    server.set_nonblocking(false)?;
    let progress = Progress::record(&[], &payload, Some(accepted), Halves::default())?;
    eprintln!(
        "kernel accepted {accepted} bytes, retained {} bytes",
        progress.pending().len()
    );
    #[cfg(feature = "telemetry")]
    let metrics = test_metrics();
    #[cfg(feature = "logging")]
    let (metrics, mut logs) = {
        live_handoff::telemetry::eden_logger::clear_filter();
        metrics.with_logging(64)
    };
    #[cfg(feature = "telemetry")]
    let mut upgrade = metrics.upgrade(Connections::handoff());
    #[cfg(not(feature = "telemetry"))]
    let mut upgrade = Upgrade::new(Connections::handoff());
    upgrade.stage(Flow::server(Endpoint {
        stream: server,
        progress,
    }))?;
    let mut committed = upgrade.prepare(child("send")?, OP, LIMIT)?.commit()?;
    assert_eq!(upgrade.status().owner, Owner::Unconfirmed);
    assert!(upgrade.resume().is_empty());
    let _ = committed.confirm(LIMIT)?;
    let status = upgrade.status();
    assert_eq!(status, committed.confirm(LIMIT)?);
    #[cfg(feature = "telemetry")]
    {
        let (late, _client) = stream()?;
        let denied = upgrade
            .track(Flow::server(late))
            .expect_err("admission closed");
        assert_eq!(denied.kind(), io::ErrorKind::WouldBlock);
        let mut output = String::new();
        metrics.export_prometheus(&mut output);
        for sample in [
            "admissions_total{shape=\"server\"}",
            "admission_errors_total{shape=\"server\"}",
            "connections_total{outcome=\"handed_off\"}",
            "control_duration_nanoseconds_count{step=\"confirm_transfer\"}",
        ] {
            assert!(output.contains(&format!("live_handoff_{sample} 1\n")));
        }
    }
    assert_eq!(
        (status.owner, status.handed_off, status.unresolved),
        (Owner::Successor, 1, 0)
    );
    assert!(
        upgrade
            .prepare(child("send")?, Operation { id: 8, ..OP }, LIMIT)
            .is_err()
    );
    let mut actual = Vec::new();
    client.read_to_end(&mut actual)?;
    assert!(committed.child.wait()?.success());
    assert_eq!(actual.len(), payload.len());
    assert_eq!(actual, payload);
    #[cfg(feature = "logging")]
    {
        use live_handoff::telemetry::{LogFields, eden_logger};
        let (sender, records) = std::sync::mpsc::channel();
        eden_logger::init(eden_logger::WriterConfig {
            target: eden_logger::LogTarget::StructuredSink,
            ..Default::default()
        });
        let _sink = eden_logger::register_sink::<LogFields, _>(move |record| {
            sender.send(record.request).expect("host sink");
        })
        .expect("install sink");
        logs.flush();
        let events: Vec<_> = records.try_iter().collect();
        for (code, value) in [
            ("LH131", "server"),
            ("LH140", "unconfirmed"),
            ("LH140", "confirmed"),
            ("LH133", "handed_off"),
        ] {
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.code == code && e.value == value)
                    .count(),
                1
            );
        }
    }
    Ok(())
}

#[test]
fn late_worker_resumes_even_after_the_coordinator_collected_parked_flows() -> io::Result<()> {
    let (server, mut peer) = stream()?;
    let (other, _second_peer) = stream()?;
    #[cfg(feature = "telemetry")]
    let metrics = test_metrics();
    #[cfg(feature = "telemetry")]
    let controller = metrics.upgrade(Connections::recycle_all());
    #[cfg(not(feature = "telemetry"))]
    let controller = Upgrade::new(Connections::recycle_all());
    let mut upgrade = controller.with_listener(TcpListener::bind(("127.0.0.1", 0))?);
    upgrade.stage(Flow::server(other))?;
    let worker = upgrade.track(Flow::server(server))?;
    let (release, after_resume) = std::sync::mpsc::channel();
    let late = thread::spawn(move || -> io::Result<()> {
        assert_eq!(worker.wait_for_change(Action::Serve, LIMIT), Action::Park);
        assert_eq!(worker.status().active, 2);
        after_resume.recv_timeout(LIMIT).map_err(io::Error::other)?;
        let Err(mut original) = worker.park() else {
            return Err(io::Error::other("late worker stranded after abort"));
        };
        assert_eq!(original.action(), Action::Serve);
        let Flow::Server(app) = original.flow() else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        app.stream.write_all(b"still A")?;
        original.finish();
        Ok(())
    });
    let result = upgrade.prepare(child("listener")?, OP, Duration::from_millis(800));
    assert_eq!(
        result.err().map(|e| e.kind()),
        Some(io::ErrorKind::TimedOut)
    );
    let first = upgrade.resume();
    assert_eq!(first.len(), 1);
    release.send(()).map_err(io::Error::other)?;
    late.join()
        .map_err(|_| io::Error::other("late worker failed"))??;
    let mut response = Vec::new();
    peer.read_to_end(&mut response)?;
    assert_eq!(response, b"still A");
    assert!(upgrade.resume().is_empty());
    assert_eq!(upgrade.status().owner, Owner::Source);
    assert_eq!((upgrade.status().active, upgrade.status().recycled), (1, 0));
    drop(first);
    #[cfg(feature = "telemetry")]
    {
        let mut output = String::new();
        metrics.export_prometheus(&mut output);
        for event in ["park_refused", "resumed", "finished", "dropped"] {
            assert!(output.contains(&format!(
                "live_handoff_workers_total{{event=\"{event}\"}} 1\n"
            )));
        }
    }
    Ok(())
}

#[cfg(feature = "shardmap")]
#[test]
fn a_tcp_only_child_cannot_accept_the_cached_service() -> io::Result<()> {
    use live_handoff::cache::{Cache, LruOptions, Options, Slot, protect_current_process};
    use std::fs;
    use std::os::unix::fs::DirBuilderExt;

    protect_current_process().map_err(io::Error::other)?;
    let mut dir = env::temp_dir().canonicalize()?;
    dir.push(format!("nh-test-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let cache = Cache::create_lru(LruOptions {
        slots: Options {
            capacity: 8,
            max_key_bytes: 32,
            max_value_bytes: 64,
            default_ttl_ms: None,
        },
        memory_limit_bytes: 512,
        payload_capacity_bytes: 1024,
    })
    .map_err(io::Error::other)?;
    cache
        .insert(b"key", b"warm", None)
        .map_err(io::Error::other)?;
    let mut slot = Slot::new(cache);
    let (server, mut client) = stream()?;
    let mut service = Upgrade::new(Connections::handoff());
    service.stage(Flow::server(server))?;
    assert!(
        service
            .prepare_cached(child("refuse")?, OP, LIMIT, &mut slot, &dir)
            .is_err()
    );
    assert_eq!(service.status().owner, Owner::Source);
    let record = dir.join("7.decision");
    assert_eq!(fs::read(&record)?, b"NH1 ABORT 7 13\n");
    assert!(!dir.join("7.sock").exists());
    // A brand new coordinator also refuses to reuse a recorded operation.
    let mut retry = Upgrade::new(Connections::handoff());
    let Err(error) = retry.prepare_cached(child("refuse")?, OP, LIMIT, &mut slot, &dir) else {
        panic!("reused operation")
    };
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&record)?, b"NH1 ABORT 7 13\n");

    let original = slot.into_cache().ok_or(io::ErrorKind::NotFound)?;
    let mut worker = service.resume().pop().ok_or(io::ErrorKind::NotFound)?;
    let Flow::Server(leg) = worker.flow() else {
        panic!("expected the original stream")
    };
    let value = original
        .get(b"key")
        .map_err(io::Error::other)?
        .ok_or(io::ErrorKind::NotFound)?;
    leg.stream.write_all(&value)?;
    let mut buf = [0; 4];
    client.read_exact(&mut buf)?;
    assert_eq!(buf, *b"warm");
    worker.finish();
    fs::remove_file(record)?;
    fs::remove_dir(dir)
}
