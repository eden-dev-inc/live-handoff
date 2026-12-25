//! Separate the control-plane pause from ordinary application round trips.
//! Local illustration only. Run in release mode on an otherwise idle machine.

#[path = "common/host.rs"]
pub mod host;
use host::Host;
use live_handoff::{Action, Connection, Connections, Flow, Operation, Shape};
use std::env;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

const WARMUP: usize = 256;
const SAMPLES: usize = 4096;
const LIMIT: Duration = Duration::from_secs(10);
const OP: Operation = Operation { id: 5, profile: 2 };

fn pair() -> io::Result<(TcpStream, TcpStream)> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let client = TcpStream::connect(listener.local_addr()?)?;
    let app = listener.accept()?.0;
    for s in [&client, &app] {
        s.set_nodelay(true)?;
        s.set_write_timeout(Some(LIMIT))?;
        s.set_read_timeout(Some(LIMIT))?;
    }
    Ok((client, app))
}

fn echo_one(s: &mut TcpStream) -> io::Result<()> {
    let mut byte = [0];
    s.read_exact(&mut byte)?;
    s.write_all(&byte)
}

fn tracked(mut worker: Connection, old: bool) -> io::Result<()> {
    for _ in 0..(WARMUP + SAMPLES) {
        assert_eq!(worker.action(), Action::Serve);
        let Flow::Server(s) = worker.flow() else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        echo_one(&mut s.stream)?;
    }
    if old {
        assert_eq!(worker.wait_for_change(Action::Serve, LIMIT), Action::Park);
        worker
            .park()
            .map_err(|_| io::Error::other("measurement aborted"))?;
    } else {
        worker.finish();
    }
    Ok(())
}

fn measure(label: &str, peer: &mut TcpStream) -> io::Result<()> {
    let mut ns = Vec::with_capacity(SAMPLES);
    for n in 0..(WARMUP + SAMPLES) {
        let start = Instant::now();
        let mut byte = [0];
        peer.write_all(&[n as u8])?;
        peer.read_exact(&mut byte)?;
        let elapsed = start.elapsed();
        assert_eq!(byte[0], n as u8);
        if n >= WARMUP {
            ns.push(elapsed.as_nanos());
        }
    }
    ns.sort_unstable();
    println!(
        "{label} | {SAMPLES} round trips | median {} ns | p99 {} ns",
        ns[SAMPLES / 2],
        ns[SAMPLES * 99 / 100]
    );
    Ok(())
}

fn main() -> io::Result<()> {
    let mut args = env::args().skip(1);
    let next = args.next();
    if next.as_deref() == Some("--receive") {
        let host = Host::new("successor");
        let active = host.receive(OP.profile, Shape::Server, LIMIT)?;
        let upgrade = host.upgrade(Connections::handoff());
        return tracked(
            upgrade.track(active.flow.ok_or(io::ErrorKind::InvalidData)?)?,
            false,
        );
    }
    let mut command = Command::new(
        next.map(std::path::PathBuf::from)
            .unwrap_or(env::current_exe()?)
            .canonicalize()?,
    );
    command.arg("--receive");
    let (mut client, mut server) = pair()?;
    let direct = thread::spawn(move || -> io::Result<()> {
        for _ in 0..(WARMUP + SAMPLES) {
            echo_one(&mut server)?;
        }
        Ok(())
    });
    measure("direct", &mut client)?;
    direct
        .join()
        .map_err(|_| io::Error::other("direct worker failed"))??;
    let (mut client, server) = pair()?;
    let host = Host::new("source");
    let mut upgrade = host.upgrade(Connections::handoff());
    let worker = upgrade.track(Flow::server(server))?;
    let old = thread::spawn(move || tracked(worker, true));
    measure("tracked on A", &mut client)?;
    let start = Instant::now();
    let mut committed = upgrade.prepare(command, OP, LIMIT)?.commit()?;
    let report = committed.confirm(LIMIT)?;
    let launch = start.elapsed();
    host.report(report);
    old.join()
        .map_err(|_| io::Error::other("source worker failed"))??;
    println!(
        "closed gate through commit {:?} | launch through confirmation {:?}",
        report.elapsed, launch
    );
    measure("tracked on B", &mut client)?;
    assert!(committed.child.wait()?.success());
    Ok(())
}
