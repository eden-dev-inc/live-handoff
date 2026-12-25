//! Exercise each connection policy on a listener with a short and a held request.

#[path = "common/host.rs"]
pub mod host;
use host::Host;
use live_handoff::{
    Action, Connection, Connections, Flow, Operation, Owner, Shape, Timeout, Upgrade,
};
use std::env;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::thread;
use std::time::Duration;

const LIMIT: Duration = Duration::from_secs(8);
const ATTEMPT: Operation = Operation {
    id: 42,
    profile: 10,
};

fn accept(upgrade: &Upgrade) -> io::Result<(TcpStream, TcpStream)> {
    let listener = upgrade.listener().ok_or(io::ErrorKind::NotConnected)?;
    let peer = TcpStream::connect(listener.local_addr()?)?;
    peer.set_read_timeout(Some(LIMIT))?;
    Ok((peer, listener.accept()?.0))
}

fn flow(upgrade: &Upgrade) -> io::Result<(TcpStream, Connection)> {
    let (mut peer, mut app) = accept(upgrade)?;
    peer.write_all(b"?")?;
    app.read_exact(&mut [0])?;
    Ok((peer, upgrade.track(Flow::server(app))?))
}

// Wait for the coordinator's request without a polling loop. A real application
// checks action() between requests and lets its reactor wake idle workers.
fn worker(mut connection: Connection, held: bool, normal_drain: bool) -> io::Result<()> {
    let mut action = connection.wait_for_change(Action::Serve, LIMIT);
    if action == Action::Drain && held {
        if normal_drain {
            // Simulated work already admitted before the upgrade.
            thread::sleep(Duration::from_millis(30));
        } else {
            action = connection.wait_for_change(Action::Drain, LIMIT);
        }
    }
    if action == Action::Park {
        // All writes have stopped. No socket is closed until the decision.
        match connection.park() {
            Ok(()) => return Ok(()),
            Err(original) => {
                connection = *original;
                action = Action::Serve;
            }
        }
    }
    let Flow::Server(app) = connection.flow() else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    if action == Action::Serve {
        // Default timeout reopened admission. Demonstrate another request on A.
        app.stream.set_read_timeout(Some(LIMIT))?;
        app.stream.read_exact(&mut [0])?;
        app.stream.write_all(b"still A")?;
    } else {
        app.stream.write_all(b"drained")?;
    }
    connection.finish();
    Ok(())
}

fn reply(mut client: TcpStream) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    client.read_to_end(&mut buf)?;
    Ok(buf)
}

fn exercise(mode: &str, next: &std::path::Path) -> io::Result<()> {
    let interval = Duration::from_millis(250);
    let policy = match mode {
        "drain" => Connections::drain(Duration::from_secs(3)).into(),
        "timeout" => Connections::drain(interval).into(),
        "stragglers" => Connections::drain(interval)
            .on_timeout(Timeout::RecycleRemaining)
            .into(),
        "recycle" => Connections::recycle_all(),
        _ => {
            return Err(io::Error::other(
                "expected drain, timeout, stragglers or recycle",
            ));
        }
    };
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let address = listener.local_addr()?;
    let host = Host::new("source");
    let mut upgrade = host.upgrade(policy).with_listener(listener);
    let (short, a) = flow(&upgrade)?;
    let (mut long, b) = flow(&upgrade)?;
    // Model a socket accepted before the gate closed but still queued
    // for dispatch when the old service relinquishes the listener.
    let late = (mode == "recycle").then(|| accept(&upgrade)).transpose()?;
    let normal = mode == "drain";
    let first = thread::spawn(move || worker(a, false, normal));
    let second = thread::spawn(move || worker(b, true, normal));
    let mut command = Command::new(next);
    command.arg("--receive");
    let mut outcome = match upgrade.prepare(command, ATTEMPT, LIMIT) {
        Ok(ready) => Some(ready.commit()?),
        Err(e) if mode == "timeout" && e.kind() == io::ErrorKind::TimedOut => None,
        Err(e) => return Err(e),
    };
    if let Some(active) = &mut outcome {
        active.confirm(LIMIT)?;
        if let Some((peer, app)) = late {
            assert!(matches!(upgrade.track(Flow::server(app)), Err(e)
                if e.kind() == io::ErrorKind::WouldBlock));
            assert!(reply(peer)?.is_empty());
        }
        let fresh = TcpStream::connect_timeout(&address, LIMIT)?;
        fresh.set_read_timeout(Some(LIMIT))?;
        assert_eq!(reply(fresh)?, b"now B");
        assert!(active.child.wait()?.success());
    } else {
        assert!(upgrade.listener().is_some());
        long.write_all(b"!")?;
    }
    first
        .join()
        .map_err(|_| io::Error::other("short worker failed"))??;
    second
        .join()
        .map_err(|_| io::Error::other("held worker failed"))??;
    let report = upgrade.status();
    host.report(report);
    let (drained, recycled, owner) = match mode {
        "timeout" => (1, 0, Owner::Source),
        "drain" => (2, 0, Owner::Successor),
        "stragglers" => (1, 1, Owner::Successor),
        _ => (0, 2, Owner::Successor),
    };
    assert_eq!(
        (report.drained, report.recycled, report.owner),
        (drained, recycled, owner)
    );
    assert_eq!(
        (report.active, report.handed_off, report.unresolved),
        (0, 0, 0)
    );
    let short = reply(short)?;
    let long = reply(long)?;
    assert_eq!(
        short,
        if drained > 0 {
            b"drained".as_slice()
        } else {
            &[]
        }
    );
    assert_eq!(
        long,
        match mode {
            "drain" => b"drained".as_slice(),
            "timeout" => b"still A".as_slice(),
            _ => &[],
        }
    );
    if normal {
        assert!(report.elapsed < Duration::from_secs(3));
    }
    println!(
        "{mode} | {drained} drained | {recycled} recycled | {owner:?} | gate closed {:?}",
        report.elapsed
    );
    Ok(())
}

fn main() -> io::Result<()> {
    let mut args = env::args().skip(1);
    let mode = args.next();
    if mode.as_deref() == Some("--receive") {
        let host = Host::new("successor");
        let Ok(active) = host.receive(ATTEMPT.profile, Shape::Listener, LIMIT) else {
            return Ok(()); // A cancelled or timed out.
        };
        let listener = active.listener.ok_or(io::ErrorKind::NotConnected)?;
        listener.accept()?.0.write_all(b"now B")?;
        return Ok(());
    }
    let next = args
        .next()
        .map(std::path::PathBuf::from)
        .unwrap_or(env::current_exe()?)
        .canonicalize()?;
    if let Some(mode) = mode {
        return exercise(&mode, &next);
    }
    for mode in ["drain", "timeout", "stragglers", "recycle"] {
        exercise(mode, &next)?;
    }
    Ok(())
}
