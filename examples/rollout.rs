//! Two live clients, two executable builds and one result per request.
//! Run with `canary`, `promote`, `rollback`, `fail`, `cancel` or `expire` and an optional absolute B path.

#[path = "common/host.rs"]
pub mod host;
use host::Host;
use live_handoff::rollout::{
    Group, Handler, Health, Limits, Member, Outcome, Phase, Refusal, Rollout, Status, Wave,
};
use live_handoff::{Connections, Flow, Operation, Owner, Shape};
use std::env;
use std::error::Error;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const RUN: Operation = Operation {
    id: 101,
    profile: 1,
};
const FINAL: Operation = Operation {
    id: 102,
    profile: 1,
};
const WAIT: Duration = Duration::from_secs(8);
const WINDOW: Duration = Duration::from_secs(1);
// This example reserves 255 for a completed application error. B lacks
// support for operation 7, which the canary demonstration sends to A.
const REJECTED: u8 = 255;

fn byte(input: &mut impl Read) -> io::Result<u8> {
    let mut b = [0];
    input.read_exact(&mut b)?;
    Ok(b[0])
}

fn eof(input: &mut impl Read) -> io::Result<()> {
    assert_eq!(input.read(&mut [0])?, 0, "duplicate result");
    Ok(())
}

// The package verifier builds independent applications at 1.0.0 and 2.0.0.
// The returned value depends on the code that actually ran.
fn build() -> u8 {
    env!("CARGO_PKG_VERSION_MAJOR")
        .parse()
        .expect("demo major fits a byte")
}

fn handle(id: u8) -> [u8; 3] {
    [id, build(), id.wrapping_add(build())]
}

// B sees only small requests on private pipes during rollout. It has no
// application socket. Report the set of handled IDs before leaving.
fn worker() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    output.write_all(&[build()])?;
    output.flush()?;
    let mut seen = 0u8;
    loop {
        let id = byte(&mut input)?;
        if id == 0 {
            return output.write_all(&[seen]).and_then(|()| output.flush());
        }
        assert_eq!(seen & (1 << id), 0, "duplicate request");
        seen |= 1 << id;
        let response = if id == 7 {
            [id, build(), REJECTED]
        } else {
            handle(id)
        };
        output.write_all(&response)?;
        output.flush()?;
    }
}

struct Candidate {
    child: Child,
    version: u8,
}

impl Candidate {
    fn prepare(path: &Path) -> io::Result<Self> {
        let child = Command::new(path)
            .arg("--worker")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut b = Self { child, version: 0 };
        b.version = byte(b.child.stdout.as_mut().expect("private output"))?;
        Ok(b)
    }

    fn send(&mut self, id: u8) -> io::Result<&mut impl Read> {
        self.child
            .stdin
            .as_mut()
            .expect("private input")
            .write_all(&[id])?;
        Ok(self.child.stdout.as_mut().expect("private output"))
    }

    fn finish(mut self, expected: u8) -> io::Result<()> {
        let output = self.send(0)?;
        assert_eq!(byte(output)?, expected);
        eof(output)?;
        assert!(self.child.wait()?.success());
        Ok(())
    }
}

impl Drop for Candidate {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

struct Peer {
    client: TcpStream,
    server: TcpStream,
    member: Member,
}

fn verify(client: &mut TcpStream, id: u8, version: u8, owner: Handler) -> io::Result<Instant> {
    let mut result = [0; 3];
    client.read_exact(&mut result)?;
    let received = Instant::now();
    let expected = if owner == Handler::Candidate && id == 7 {
        REJECTED
    } else {
        id.wrapping_add(version)
    };
    assert_eq!(result, [id, version, expected]);
    println!(
        "request={id} handler={owner:?} build={version} result={}",
        result[2]
    );
    Ok(received)
}

impl Peer {
    fn connect(rollout: &Rollout) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let client = TcpStream::connect(listener.local_addr()?)?;
        let server = listener.accept()?.0;
        for socket in [&client, &server] {
            socket.set_read_timeout(Some(WAIT))?;
            socket.set_write_timeout(Some(WAIT))?;
        }
        // Both clients belong to this host-controlled loopback fixture.
        Ok(Self {
            client,
            server,
            member: rollout.register(Some(Group(7)))?,
        })
    }

    fn exchange(&mut self, id: u8, expected: Handler, b: &mut Candidate) -> Result<Duration> {
        let sent = Instant::now();
        self.client.write_all(&[id, b'\n'])?;
        let seq = byte(&mut self.server)?;
        let request = self.member.begin()?;
        let handler = request.handler();
        assert_eq!(handler, expected);
        assert_eq!(byte(&mut self.server)?, b'\n');
        let (response, version) = match handler {
            Handler::Source => (handle(seq), build()),
            Handler::Candidate => {
                let mut response = [0; 3];
                b.send(seq)?.read_exact(&mut response)?;
                (response, b.version)
            }
        };
        self.server.write_all(&response)?;
        request.finish(if response[2] == REJECTED {
            Outcome::Failed
        } else {
            Outcome::Success
        });
        let received = verify(&mut self.client, id, version, handler)?;
        Ok(received.duration_since(sent))
    }

    fn close(mut self) -> io::Result<()> {
        self.server.shutdown(Shutdown::Write)?;
        eof(&mut self.client)
    }
}

fn healthy(rollout: &Rollout) {
    let deadline = Instant::now() + WAIT;
    while rollout.status().health != Health::Healthy {
        assert!(Instant::now() < deadline, "missing healthy observations");
        thread::sleep(Duration::from_millis(5));
    }
}

// Final promotion starts a fresh process of the exact same build through
// the existing TCP protocol. Only this process ever receives a service socket.
fn receive() -> Result<()> {
    let host = Host::new("successor");
    let active = host.receive(FINAL.profile, Shape::Server, WAIT)?;
    assert_eq!(active.operation, FINAL);
    let Some(Flow::Server(mut client)) = active.flow else {
        return Err("missing stream".into());
    };
    let id = byte(&mut client.stream)?;
    assert_eq!(byte(&mut client.stream)?, b'\n');
    client.stream.write_all(&handle(id))?;
    Ok(())
}

fn report(s: Status, replies: usize) {
    #[cfg(feature = "telemetry")]
    eprintln!(
        "rollout_ns source={} candidate={}",
        s.source.total_latency.as_nanos(),
        s.candidate.total_latency.as_nanos()
    );
    println!("phase={:?} requests={replies}", s.phase);
}

fn run(mode: &str, path: &Path) -> Result<()> {
    let wave = match mode {
        "canary" => Wave::Canary(50),
        "promote" | "fail" | "cancel" => Wave::BlueGreen,
        "rollback" => Wave::Group(Group(7)),
        "expire" => Wave::Canary(80),
        _ => return Err("expected canary, promote, rollback, fail, cancel or expire".into()),
    };
    let starting = Instant::now();
    let mut b = Candidate::prepare(path)?;
    let startup = starting.elapsed();
    let version = b.version;
    println!("prepared A={} B={version}", build());
    let expires = Instant::now()
        + if mode == "expire" {
            WINDOW * 2
        } else {
            WAIT * 3
        };
    let host = Host::new("source");
    let limits = Limits {
        window: WINDOW,
        min_samples: 1,
        max_error_bps: 0,
        max_latency: WAIT,
    };
    #[cfg(feature = "telemetry")]
    let r = host.metrics.rollout(RUN, expires, limits)?;
    #[cfg(not(feature = "telemetry"))]
    let r = Rollout::new(RUN, expires, limits)?;
    let mut fast = Peer::connect(&r)?;
    let mut slow = Peer::connect(&r)?;
    fast.exchange(1, Handler::Source, &mut b)?;

    // The second client withholds the end of a real request. Its pinned
    // assignment holds no lock, so the first client can move immediately.
    slow.client.write_all(&[2])?;
    let seq = byte(&mut slow.server)?;
    let slow_id = slow.member.id();
    let stalled = slow.member.begin()?;
    assert_eq!(stalled.handler(), Handler::Source);
    let preview = r.preview(&wave)?;
    // This operation and enrollment order split the two peers at 50%.
    // Always inspect the preview. A percentage is a bucket threshold, so
    // a different pair of clients could both land on the same side.
    let slow_next = if mode == "canary" {
        Handler::Source
    } else {
        Handler::Candidate
    };
    let selected = |id| {
        preview
            .iter()
            .find(|entry| entry.id == id)
            .and_then(|entry| entry.next)
    };
    assert_eq!(selected(fast.member.id()), Some(Handler::Candidate));
    assert_eq!(selected(slow_id), Some(slow_next));
    assert_eq!(r.status().phase, Phase::Ready);
    let advancing = Instant::now();
    r.advance(&wave)?;
    let advance = advancing.elapsed();
    assert_eq!(r.assignments(), preview);
    let first_b = fast.exchange(3, Handler::Candidate, &mut b)?;
    assert_eq!(r.status().in_flight, 1);
    slow.client.write_all(b"\n")?;
    assert_eq!(byte(&mut slow.server)?, b'\n');
    assert_eq!(stalled.handler(), Handler::Source);
    slow.server.write_all(&handle(seq))?;
    stalled.finish(Outcome::Success);
    verify(&mut slow.client, 2, build(), Handler::Source)?;
    if mode == "fail" {
        // B replies with an application error. The client stays connected.
        slow.exchange(7, Handler::Candidate, &mut b)?;
        assert_eq!(r.status().phase, Phase::Paused);
        assert_eq!(r.advance(&wave), Err(Refusal::Health(Health::ErrorLimit)));
        r.rollback()?;
        slow.exchange(5, Handler::Source, &mut b)?;
        b.finish((1 << 3) | (1 << 7))?;
        let s = r.status();
        assert_eq!((s.live, s.in_flight, s.candidate.failed), (2, 0, 1));
        assert_eq!((s.source.completed, s.candidate.completed), (3, 2));
        assert_eq!(s.phase, Phase::RolledBack);
        slow.close()?;
        fast.close()?;
        report(s, 5);
        return Ok(());
    }
    if mode == "cancel" {
        // The peer closes during a B request, before its final delimiter.
        slow.client.write_all(&[4])?;
        slow.client.shutdown(Shutdown::Write)?;
        assert_eq!(byte(&mut slow.server)?, 4);
        let cancelled = slow.member.begin()?;
        assert_eq!(cancelled.handler(), Handler::Candidate);
        eof(&mut slow.server)?;
        drop(cancelled);
        assert!(matches!(slow.member.begin(), Err(Refusal::Disconnected)));
        assert_eq!(r.status().phase, Phase::Paused);
        assert_eq!(r.advance(&wave), Err(Refusal::Health(Health::ErrorLimit)));
        r.rollback()?;
        fast.exchange(5, Handler::Source, &mut b)?;
        b.finish(1 << 3)?;
        let s = r.status();
        assert_eq!((s.live, s.in_flight, s.candidate.failed), (1, 0, 1));
        assert_eq!((s.source.completed, s.candidate.completed), (3, 2));
        assert_eq!(s.phase, Phase::RolledBack);
        slow.close()?;
        fast.close()?;
        report(s, 4);
        return Ok(());
    }
    slow.exchange(4, slow_next, &mut b)?;

    if mode == "canary" {
        // The chosen connection keeps B across exchanges. Rollback changes
        // only future work. Neither peer opens a replacement connection.
        fast.exchange(5, Handler::Candidate, &mut b)?;
        let reverting = Instant::now();
        r.rollback()?;
        let rollback = reverting.elapsed();
        let first_a = fast.exchange(6, Handler::Source, &mut b)?;
        slow.exchange(7, Handler::Source, &mut b)?;
        b.finish((1 << 3) | (1 << 5))?;
        let s = r.status();
        assert_eq!(s.phase, Phase::RolledBack);
        assert_eq!(s.live, 2);
        assert_eq!(
            (s.source.completed, s.candidate.completed, s.in_flight),
            (5, 2, 0)
        );
        fast.close()?;
        slow.close()?;
        // Keep the reply transcript deterministic. Measure transitions and
        // client round trips separately, with no terminal output in a timer.
        eprintln!(
            "canary_ns startup={} advance={} first_b_rtt={} rollback={} first_a_rtt={}",
            startup.as_nanos(),
            advance.as_nanos(),
            first_b.as_nanos(),
            rollback.as_nanos(),
            first_a.as_nanos()
        );
        report(s, 7);
        return Ok(());
    }

    slow.close()?;
    r.pause()?;
    assert_eq!(r.status().phase, Phase::Paused);

    if mode != "promote" {
        if mode == "rollback" {
            r.rollback()?;
            assert_eq!(r.status().phase, Phase::RolledBack);
        } else {
            thread::sleep(expires.saturating_duration_since(Instant::now()));
            assert_eq!(r.status().phase, Phase::Expired);
        }
        fast.exchange(5, Handler::Source, &mut b)?;
        fast.close()?;
        b.finish((1 << 3) | (1 << 4))?;
        let s = r.status();
        assert_eq!(
            (s.source.completed, s.candidate.completed, s.in_flight),
            (3, 2, 0)
        );
        report(s, 5);
        return Ok(());
    }

    healthy(&r);
    r.advance(&Wave::BlueGreen)?;
    fast.exchange(5, Handler::Candidate, &mut b)?;
    healthy(&r);
    r.seal()?;
    b.finish((1 << 3) | (1 << 4) | (1 << 5))?;
    let mut upgrade = host.upgrade(Connections::handoff());
    upgrade.stage(Flow::server(fast.server))?;
    let mut command = Command::new(path);
    command.arg("--receive");
    let ready = upgrade.prepare(command, FINAL, WAIT)?;
    r.promote(FINAL)?;
    let mut committed = ready.commit()?;
    r.confirm(FINAL, committed.status().owner)?;
    assert_eq!(r.status().phase, Phase::Unconfirmed(FINAL));
    let transfer = committed.confirm(WAIT)?;
    host.report(transfer);
    assert_eq!(transfer.operation, Some(FINAL.id));
    assert_eq!(
        (transfer.owner, transfer.handed_off, transfer.unresolved),
        (Owner::Successor, 1, 0)
    );
    r.confirm(FINAL, transfer.owner)?;
    assert!(fast.member.begin().is_err());
    fast.client.write_all(&[6, b'\n'])?;
    verify(&mut fast.client, 6, version, Handler::Candidate)?;
    eof(&mut fast.client)?;
    assert!(committed.child.wait()?.success());
    let s = r.status();
    assert_eq!(
        (s.source.completed, s.candidate.completed, s.in_flight),
        (2, 3, 0)
    );
    assert_eq!(s.phase, Phase::Promoted(FINAL));
    report(s, 6);
    Ok(())
}

fn main() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let mode = args.next().unwrap_or_else(|| "promote".into());
    let path = args
        .next()
        .map(PathBuf::from)
        .unwrap_or(env::current_exe()?);
    match mode.to_str() {
        Some("--worker") => Ok(worker()?),
        Some("--receive") => receive(),
        Some(mode) if path.is_absolute() => run(mode, &path),
        _ => Err("expected a mode and optionally an absolute path to build B".into()),
    }
}
