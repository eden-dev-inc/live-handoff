//! Loopback-only observer for the server and proxy examples.
//! The observer is a client, never a holder of either service-side socket.

use crate::host::Host;
use live_handoff::{Connection, Connections, Flow, Operation, Owner, Shape};
use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{self, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

pub const LIMIT: Duration = Duration::from_secs(8);
const PROFILE: u64 = 1;
const OP: Operation = Operation {
    id: 101,
    profile: PROFILE,
};

pub fn loopback() -> io::Result<TcpListener> {
    TcpListener::bind(("127.0.0.1", 0))
}

pub fn bounded(socket: TcpStream) -> io::Result<TcpStream> {
    socket.set_read_timeout(Some(LIMIT))?;
    socket.set_write_timeout(Some(LIMIT))?;
    Ok(socket)
}

pub fn read_exact(stream: &mut TcpStream, expected: &[u8]) -> io::Result<()> {
    let mut buf = vec![0; expected.len()];
    stream.read_exact(&mut buf)?;
    assert_eq!(buf, expected);
    Ok(())
}

pub fn eof(stream: &mut TcpStream) -> io::Result<()> {
    assert_eq!(
        stream.read(&mut [0])?,
        0,
        "extra bytes or a missing half-close"
    );
    Ok(())
}

fn sockets(flow: &Flow) -> io::Result<String> {
    fn inode(s: &TcpStream) -> io::Result<u64> {
        Ok(fs::metadata(format!("/proc/self/fd/{}", s.as_raw_fd()))?.ino())
    }
    match flow {
        Flow::Server(a) => Ok(inode(&a.stream)?.to_string()),
        Flow::Proxy { client, upstream } => Ok(format!(
            "{}/{}",
            inode(&client.stream)?,
            inode(&upstream.stream)?
        )),
    }
}

fn note(flow: &Flow) -> io::Result<()> {
    println!(
        "socket {} {} {}",
        sockets(flow)?,
        process::id(),
        env!("CARGO_PKG_VERSION")
    );
    Ok(())
}

/// Launch the approved second build. On refusal the caller resumes on A.
fn transfer(host: &Host, flow: Flow, path: &Path, mode: &str) -> io::Result<Option<Connection>> {
    note(&flow)?;
    let mut upgrade = host.upgrade(Connections::handoff());
    upgrade.stage(flow)?;
    let mut command = Command::new(path);
    command.args(["--receive", mode]);
    match upgrade.prepare(command, OP, LIMIT) {
        Err(_) if mode == "refuse" => {}
        Err(error) => return Err(error),
        Ok(staged) if mode == "abort" => staged.abort(),
        Ok(staged) => {
            assert_eq!(mode, "handoff");
            let mut committed = staged.commit()?;
            assert_eq!(committed.status().owner, Owner::Unconfirmed);
            // The operator loses the first successful command response.
            let _ = committed.confirm(LIMIT)?;
            let report = committed.confirm(LIMIT)?;
            host.report(report);
            assert_eq!(report.owner, Owner::Successor);
            assert_eq!((report.handed_off, report.unresolved), (1, 0));
            eprintln!("{} committed once, pause {:?}", OP.id, report.elapsed);
            return Ok(None);
        }
    }
    host.report(upgrade.status());
    assert_eq!(upgrade.status().owner, Owner::Source);
    let mut workers = upgrade.resume();
    assert_eq!(workers.len(), 1);
    let mut worker = workers
        .pop()
        .ok_or_else(|| io::Error::other("missing worker"))?;
    note(worker.flow())?;
    Ok(Some(worker))
}

pub trait Service {
    const SHAPE: Shape;
    fn start(host: &Host, client: TcpStream, upstream_port: u16) -> io::Result<Flow>;
    fn resume(host: &Host, flow: &mut Flow) -> io::Result<()>;
}

fn line(lines: &mut BufReader<ChildStdout>) -> io::Result<String> {
    let mut text = String::new();
    if lines.read_line(&mut text)? == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(text.trim().to_owned())
}

pub fn run<S: Service>() -> io::Result<()> {
    let mut args = env::args().skip(1);
    let action = args.next().unwrap_or_else(|| "handoff".into());
    let this = env::current_exe()?;
    if action == "--receive" {
        let mode = args.next().ok_or(io::ErrorKind::InvalidInput)?;
        let profile = if mode == "refuse" {
            PROFILE + 1
        } else {
            PROFILE
        };
        let host = Host::new("successor");
        match host.receive(profile, S::SHAPE, LIMIT) {
            Err(_) if matches!(mode.as_str(), "abort" | "refuse") => return Ok(()),
            Err(e) => return Err(e),
            Ok(active) => {
                assert_eq!(active.operation, OP);
                let mut flow = active.flow.ok_or(io::ErrorKind::InvalidData)?;
                note(&flow)?;
                S::resume(&host, &mut flow)?;
                println!("finished");
                return Ok(());
            }
        }
    }
    if action == "--source" {
        let mode = args.next().ok_or(io::ErrorKind::InvalidInput)?;
        let path = args.next().ok_or(io::ErrorKind::InvalidInput)?;
        let upstream = args
            .next()
            .and_then(|v| v.parse().ok())
            .ok_or(io::ErrorKind::InvalidInput)?;
        let listener = loopback()?;
        println!("{}", listener.local_addr()?.port());
        let (front, _) = listener.accept()?;
        drop(listener);
        let host = Host::new("source");
        let flow = S::start(&host, bounded(front)?, upstream)?;
        if let Some(mut worker) = transfer(&host, flow, Path::new(&path), &mode)? {
            S::resume(&host, worker.flow())?;
            worker.finish();
            println!("finished");
        }
        return Ok(());
    }
    if !matches!(action.as_str(), "handoff" | "refuse" | "abort") {
        return Err(io::Error::other(
            "expected handoff, refuse or abort, then an optional successor path",
        ));
    }
    let next = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| this.clone())
        .canonicalize()?;
    observe::<S>(&this, &next, &action)
}

// The client sends its final fragment only after observing source exit.
// For the proxy it sends FIN before transfer and waits to finish the response.
fn observe<S: Service>(this: &Path, next: &Path, mode: &str) -> io::Result<()> {
    let upstream = loopback()?;
    let mut source = Command::new(this)
        .args(["--source", mode])
        .arg(next)
        .arg(upstream.local_addr()?.port().to_string())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut lines = BufReader::new(source.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?);
    let port = line(&mut lines)?.parse::<u16>().map_err(io::Error::other)?;
    let mut client = bounded(TcpStream::connect(("127.0.0.1", port))?)?;
    let mut backend = if S::SHAPE == Shape::Proxy {
        Some(bounded(upstream.accept()?.0)?)
    } else {
        None
    };
    client.write_all(b"one\n")?;
    if let Some(back) = &mut backend {
        read_exact(back, b"one\n")?;
        back.write_all(b"ok-one\n")?;
    }
    read_exact(&mut client, b"ok-one\n")?;
    client.write_all(b"tw")?;
    if backend.is_some() {
        client.write_all(b"o\n")?;
        client.shutdown(Shutdown::Write)?;
    }
    let before = line(&mut lines)?;
    let after = line(&mut lines)?;
    let a: Vec<_> = before.split_whitespace().collect();
    let b: Vec<_> = after.split_whitespace().collect();
    assert_eq!((a.len(), b.len()), (4, 4));
    assert_eq!(a[1], b[1]);
    assert_eq!(a[2], source.id().to_string());
    if mode == "handoff" {
        assert_ne!(a[2], b[2]);
        assert!(source.wait()?.success());
    } else {
        assert_eq!(a[2], b[2]);
        assert!(source.try_wait()?.is_none());
    }
    let start = Instant::now();
    if let Some(mut back) = backend {
        read_exact(&mut back, b"two\n")?;
        eof(&mut back)?;
        back.write_all(b"ok-")?;
        back.write_all(b"two\n")?;
        back.shutdown(Shutdown::Write)?;
    } else {
        client.write_all(b"o\n")?;
        client.shutdown(Shutdown::Write)?;
    }
    read_exact(&mut client, b"ok-two\n")?;
    eof(&mut client)?;
    let exchange = start.elapsed();
    assert_eq!(line(&mut lines)?, "finished");
    assert!(source.wait()?.success());
    let mut trailing = String::new();
    lines.read_to_string(&mut trailing)?;
    assert!(trailing.is_empty());
    upstream.set_nonblocking(true)?;
    assert_eq!(
        upstream.accept().err().map(|e| e.kind()),
        Some(io::ErrorKind::WouldBlock)
    );
    println!(
        "{:?} {mode} | sockets {} | pid {} -> {} | build {} -> {} | effects one,two | source exited | final exchange {:?}",
        S::SHAPE,
        a[1],
        a[2],
        b[2],
        a[3],
        b[3],
        exchange
    );
    Ok(())
}
