//! A synthetic counter service. The observer keeps its original client socket.
//! The source and successor may be two separately compiled application builds.
#[path = "common/host.rs"]
pub mod host;
use host::Host;
use live_handoff::cache::{
    Cache, LruOptions, MemoryPolicy, Options, Profile, RetainedCodecShardMap, Slot, Staged,
    protect_current_process,
};
use live_handoff::{Connections, Flow, Operation, Owner, Shape};
use std::env;
use std::fs::{self, DirBuilder};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Visits = RetainedCodecShardMap<String, u64>;
const LIMIT: Duration = Duration::from_secs(10);
const OP: Operation = Operation { id: 1, profile: 17 };
const LIMITS: LruOptions = LruOptions {
    slots: Options {
        capacity: 8,
        max_key_bytes: 64,
        max_value_bytes: 128,
        default_ttl_ms: None,
    },
    memory_limit_bytes: 1024,
    payload_capacity_bytes: 2048,
};

fn view(cache: Cache) -> Result<Visits> {
    Ok(Visits::from_retained_engine("metrics", cache)?)
}

// This example has exactly one retained key. Read its original absolute
// deadline without extending it or rewriting the entry.
fn expiry(items: &Visits) -> Result<u64> {
    let mut deadline = None;
    items.retained_engine().visit_prefix(b"", |_, _, value| {
        deadline = value;
        false
    });
    deadline.ok_or_else(|| "expected an expiring counter".into())
}

fn socket_id(stream: &TcpStream) -> io::Result<u64> {
    Ok(fs::metadata(format!("/proc/self/fd/{}", stream.as_raw_fd()))?.ino())
}

fn request(stream: &mut TcpStream, expected: &[u8; 4]) -> io::Result<()> {
    let mut bytes = [0; 4];
    stream.read_exact(&mut bytes)?;
    assert_eq!(&bytes, expected);
    Ok(())
}

fn serve(flow: &mut Flow, cache: Cache, local: &Arc<AtomicU64>) -> Result<()> {
    let Flow::Server(leg) = flow else {
        return Err("expected server".into());
    };
    let items = view(cache)?;
    request(&mut leg.stream, b"GET\n")?;
    // B initializes its own Arc. Only the encoded number and its expiry moved.
    let visits = items.get("visits")?.ok_or("missing visits")?;
    let initial = local.swap(visits, Ordering::SeqCst);
    let socket = socket_id(&leg.stream)?;
    let deadline = expiry(&items)?;
    writeln!(leg.stream, "READ {socket} {visits} {deadline} {initial}")?;
    Ok(())
}

fn source(dir: &Path, mode: &str, next: &Path) -> Result<()> {
    protect_current_process()?;
    let local = Arc::new(AtomicU64::new(40));
    let items = view(Cache::create_lru(LIMITS)?)?;
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    println!("{}", listener.local_addr()?.port());
    let (mut client, _) = listener.accept()?;
    drop(listener);
    client.set_read_timeout(Some(LIMIT))?;
    client.set_write_timeout(Some(LIMIT))?;
    request(&mut client, b"ADD\n")?;
    let count = local.fetch_add(1, Ordering::SeqCst) + 1;
    assert!(items.try_insert_ref_with_ttl("visits", &count, Some(60_000))?);
    writeln!(
        client,
        "ACK {} {count} {}",
        socket_id(&client)?,
        expiry(&items)?
    )?;

    let host = Host::new("source");
    let mut service = host.upgrade(Connections::handoff());
    service.stage(Flow::server(client))?;
    let mut slot = Slot::new(items.into_retained_engine());
    let mut command = Command::new(next);
    command.arg("--receive").arg(dir).arg(mode);
    match service.prepare_cached(command, OP, LIMIT, &mut slot, dir) {
        Ok(ready) if mode == "abort" => ready.abort()?,
        Ok(ready) => {
            assert_ne!(mode, "refuse");
            let mut owner = ready.commit()?;
            if mode == "abandon" {
                // B exits after receiving the commit, without activating.
                // Wait until its log and scrape are complete before inspecting A.
                assert!(owner.child.wait()?.success());
                let error = owner.confirm(LIMIT).expect_err("no activation");
                assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
                assert_eq!(owner.status().owner, Owner::Unconfirmed);
            } else if mode == "interrupt" {
                // B has the decision but has not activated the cache. The
                // source must remain closed even if it loses its reply.
                let error = owner
                    .confirm(Duration::from_millis(150))
                    .expect_err("still pending");
                assert_eq!(error.kind(), io::ErrorKind::TimedOut);
                assert_eq!(owner.status().owner, Owner::Unconfirmed);
            } else {
                assert_eq!(owner.confirm(LIMIT)?.owner, Owner::Successor);
            }
        }
        Err(_) if mode == "refuse" => {}
        Err(error) => return Err(error.into()),
    }

    host.report(service.status());
    if matches!(mode, "abort" | "refuse") {
        assert_eq!(service.status().owner, Owner::Source);
        let cache = slot.into_cache().ok_or("abort lost the original cache")?;
        let mut workers = service.resume();
        assert_eq!(workers.len(), 1);
        let mut worker = workers.pop().ok_or("abort lost the original socket")?;
        serve(worker.flow(), cache, &local)?;
        worker.finish();
    } else {
        assert!(slot.into_cache().is_none());
        assert!(service.resume().is_empty());
    }
    Ok(())
}

fn successor(dir: &Path, mode: &str) -> Result<()> {
    protect_current_process()?;
    let local = Arc::new(AtomicU64::new(0));
    let mut expected = Profile {
        limits: LIMITS,
        memory: MemoryPolicy::Pageable,
    };
    if mode == "refuse" {
        expected.limits.memory_limit_bytes /= 2;
    }
    #[cfg(feature = "telemetry")]
    let host = Host::new("successor");
    let import = |stream: &mut std::os::unix::net::UnixStream, peer| {
        // SAFETY: this synthetic service starts only the two trusted builds
        // with the same engine. The parent has exclusive custody, consumed
        // its final handle and stopped all writers. The library verified the
        // launcher's kernel identity on this private connection.
        #[expect(
            unsafe_code,
            reason = "the host owns the exact-build and exclusive custody contract"
        )]
        unsafe {
            Staged::receive(stream, peer)
        }
    };
    #[cfg(feature = "telemetry")]
    let receive =
        host.metrics
            .receive_cached(OP.profile, Shape::Server, LIMIT, dir, expected, import);
    #[cfg(not(feature = "telemetry"))]
    let receive = live_handoff::cache::Pending::receive(
        OP.profile,
        Shape::Server,
        LIMIT,
        dir,
        expected,
        import,
    );
    let pending = match receive {
        Err(e) if mode == "refuse" && e.to_string() == "cache operation or profile mismatch" => {
            fs::write(dir.join("refused"), b"limits")?;
            return Ok(());
        }
        Err(_) if mode == "abort" => return Ok(()),
        result => result?,
    };
    assert_eq!(pending.operation(), OP);
    if mode == "abandon" {
        drop(pending);
        println!("abandoned");
        return Ok(());
    }
    if mode == "interrupt" {
        println!("pending");
        let end = Instant::now() + LIMIT;
        while !dir.join("continue").try_exists()? {
            if Instant::now() >= end {
                return Err("activation wait expired".into());
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
    let active = pending.activate()?;
    assert_eq!(active.tcp.operation, OP);
    let mut flow = active.tcp.flow.ok_or("missing original connection")?;
    serve(&mut flow, active.cache, &local)?;
    println!("finished");
    Ok(())
}

struct Run(PathBuf, Child);

impl Drop for Run {
    fn drop(&mut self) {
        let _ = self.1.kill();
        let _ = self.1.wait();
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn line(input: &mut impl BufRead) -> Result<String> {
    let mut s = String::new();
    if input.read_line(&mut s)? == 0 {
        return Err("missing reply".into());
    }
    Ok(s.trim_end().to_owned())
}

fn observe(mode: &str, next: PathBuf) -> Result<()> {
    if !matches!(
        mode,
        "handoff" | "abort" | "refuse" | "interrupt" | "abandon"
    ) {
        return Err("expected handoff, abort, refuse, interrupt or abandon".into());
    }
    let mut nonce = [0; 8];
    fs::File::open("/dev/urandom")?.read_exact(&mut nonce)?;
    let dir = env::temp_dir()
        .canonicalize()?
        .join(format!("nh-{:016x}", u64::from_be_bytes(nonce)));
    let mut command = Command::new(env::current_exe()?);
    command
        .arg("--source")
        .arg(&dir)
        .arg(mode)
        .arg(next.canonicalize()?)
        .stdout(Stdio::piped());
    DirBuilder::new().mode(0o700).create(&dir)?;
    let child = command.spawn().inspect_err(|_| {
        let _ = fs::remove_dir(&dir);
    })?;
    let mut run = Run(dir, child);
    let mut events = BufReader::new(run.1.stdout.take().ok_or("no service output")?);
    let port = line(&mut events)?.parse::<u16>()?;
    let mut client = BufReader::new(TcpStream::connect(("127.0.0.1", port))?);
    client.get_ref().set_read_timeout(Some(LIMIT))?;
    client.get_ref().set_write_timeout(Some(LIMIT))?;
    client.get_mut().write_all(b"ADD\n")?;
    let ack = line(&mut client)?;
    let fields: Vec<_> = ack.split_whitespace().collect();
    let ["ACK", socket, "41", expiry] = fields.as_slice() else {
        return Err("expected exactly one acknowledged increment".into());
    };
    if mode == "abandon" {
        assert!(run.1.wait()?.success());
        assert_eq!(line(&mut events)?, "abandoned");
        assert_eq!(client.read(&mut [0])?, 0);
        let record = fs::read_to_string(run.0.join("1.decision"))?;
        assert_eq!(record.lines().count(), 1);
        assert!(record.starts_with("NH1 COMMIT 1 17 "));
        println!("abandon: one ACK, committed, no activation, source fenced");
        return Ok(());
    }
    let transferred = matches!(mode, "handoff" | "interrupt");
    if transferred {
        assert!(run.1.wait()?.success());
    }
    // No reconnect. The ADD has already committed. Only read its result.
    client.get_mut().write_all(b"GET\n")?;
    if mode == "interrupt" {
        assert_eq!(line(&mut events)?, "pending");
        client
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(150)))?;
        let error = client
            .read(&mut [0])
            .expect_err("no admission until activation");
        assert!(matches!(
            error.kind(),
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
        ));
        client.get_ref().set_read_timeout(Some(LIMIT))?;
        fs::write(run.0.join("continue"), b"activate")?;
    }
    let local = if transferred { 0 } else { 41 };
    assert_eq!(
        line(&mut client)?,
        format!("READ {socket} 41 {expiry} {local}")
    );
    assert_eq!(client.read(&mut [0])?, 0);
    if transferred {
        assert_eq!(line(&mut events)?, "finished");
    } else {
        assert!(run.1.wait()?.success());
    }
    if mode == "refuse" {
        assert_eq!(fs::read(run.0.join("refused"))?, b"limits");
    }
    let record = fs::read_to_string(run.0.join("1.decision"))?;
    assert_eq!(record.lines().count(), 1);
    if transferred {
        assert!(record.starts_with("NH1 COMMIT 1 17 "));
    } else {
        assert_eq!(record, "NH1 ABORT 1 17\n");
    }
    println!("{mode}: same TCP socket, one ACK, visits=41, expiry_ms={expiry}, local={local}");
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [role, dir, mode, next] if role == "--source" => {
            source(Path::new(dir), mode, Path::new(next))
        }
        [role, dir, mode] if role == "--receive" => successor(Path::new(dir), mode),
        [] => observe("handoff", env::current_exe()?),
        [mode] => observe(mode, env::current_exe()?),
        [mode, next] => observe(mode, next.into()),
        _ => Err(
            "usage: cache [handoff|abort|refuse|interrupt|abandon] [successor executable]".into(),
        ),
    }
}
