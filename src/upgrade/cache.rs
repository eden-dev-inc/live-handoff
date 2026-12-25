//! Coordinate one retained Format 5 cache with the service's TCP upgrade.
//!
//! The service owns the private state directory, peer trust and the application
//! safe point. Both processes call [`protect_current_process`] before acquiring
//! backing. Drop all typed views before preparing the last cache handle. Use
//! [`Upgrade::prepare_cached`] on A and [`Pending::receive`] on B. A single
//! decision binds both resources. Only [`Pending::activate`] releases either.
//!
//! The library never interprets arbitrary native memory. The host performs the
//! unsafe ShardMap import inside the receive callback, after verifying its own
//! deployment's exclusive custody and build compatibility. See the cache example.

use super::{Activation, Committed, Operation, Shape, Upgrade};
use crate::flow::invalid;
use crate::gate::Report;
use crate::observe::Step;
use crate::wire::{self, Channel, remaining};
use shardmap::succession::{self, Readiness, authenticate_peer};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

pub use shardmap::succession::{
    Cache, EngineBuildDigest, Error, LruOptions, MemoryPolicy, Options, Peer, QualifiedBuildPair,
    Staged, protect_current_process,
};
pub use shardmap::{RetainedCodecError, RetainedCodecShardMap};

/// A's last handle. It is taken while staged and restored on a confirmed abort.
pub struct Slot(Option<Cache>);

impl Slot {
    /// Supply an active retained cache after releasing the application's views.
    pub fn new(cache: Cache) -> Self {
        Self(Some(cache))
    }

    /// Recover the active handle before preparation or following a safe abort.
    /// A committed or indeterminate operation leaves no handle here.
    pub fn into_cache(self) -> Option<Cache> {
        self.0
    }
}

/// B's independently configured admission requirements. Choose the same
/// namespace and codecs in both builds and bind them to the application profile.
#[derive(Clone, Copy, Debug)]
pub struct Profile {
    /// Exact key, value, slot, TTL, logical and physical byte limits.
    pub limits: LruOptions,
    /// Required backing residency on both sides.
    pub memory: MemoryPolicy,
}

fn identity(op: Operation) -> succession::Operation {
    let mut id = [0; 16];
    id[..8].copy_from_slice(&op.id.to_be_bytes());
    id[8..].copy_from_slice(&op.profile.to_be_bytes());
    succession::Operation(id)
}

fn check_directory(dir: &Path) -> io::Result<()> {
    let meta = dir.symlink_metadata()?;
    if !dir.is_absolute()
        || !meta.is_dir()
        || meta.uid() != Peer::current().uid
        || meta.mode() & 0o077 != 0
    {
        return Err(invalid(
            "expected a private absolute directory owned by the service",
        ));
    }
    Ok(())
}

fn journal_path(dir: &Path, op: Operation) -> PathBuf {
    dir.join(format!("{}.decision", op.id))
}

fn socket_path(dir: &Path, op: Operation) -> PathBuf {
    dir.join(format!("{}.sock", op.id))
}

fn committed(op: Operation, ready: Readiness) -> String {
    format!(
        "NH1 COMMIT {} {} {} {:032x} {}\n",
        op.id,
        op.profile,
        ready.recipient.pid,
        u128::from_be_bytes(ready.backing.store),
        ready.generation
    )
}

// One exclusive file per attempt. Reserve and sync the name before transferring
// resources. A partial or missing record never authorizes service.
struct Journal {
    file: File,
    op: Operation,
    decided: bool,
}

impl Journal {
    fn reserve(dir: &Path, op: Operation) -> io::Result<Self> {
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(journal_path(dir, op))?;
        File::open(dir)?.sync_all()?;
        Ok(Self {
            file,
            op,
            decided: false,
        })
    }

    fn record(&mut self, decision: &str) -> io::Result<()> {
        // An ambiguous write must never be followed by a second decision.
        self.decided = true;
        self.file.write_all(decision.as_bytes())?;
        self.file.sync_all()
    }

    fn abort(&mut self) -> io::Result<()> {
        self.record(&format!("NH1 ABORT {} {}\n", self.op.id, self.op.profile))
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        if !self.decided {
            let _ = self.abort();
        }
    }
}

struct Rendezvous(PathBuf);

impl Drop for Rendezvous {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn connect(
    listener: &UnixListener,
    tcp: &mut super::Prepared<'_>,
    peer: Peer,
) -> io::Result<UnixStream> {
    listener.set_nonblocking(true)?;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                authenticate_peer(&stream, peer).map_err(io::Error::other)?;
                return Ok(stream);
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                if tcp
                    .child
                    .as_mut()
                    .expect("live child")
                    .try_wait()?
                    .is_some()
                {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                thread::sleep(remaining(tcp.end)?.min(Duration::from_millis(1)));
            }
            Err(err) => return Err(err),
        }
    }
}

/// Both participants are staged and unable to serve. Dropping aborts before
/// the decision. Use [`Prepared::abort`] to observe any restoration failure.
#[must_use = "commit or abort both participants"]
pub struct Prepared<'a> {
    tcp: Option<super::Prepared<'a>>,
    slot: &'a mut Slot,
    parked: Option<succession::Prepared>,
    journal: Journal,
}

impl Upgrade {
    /// Prepare TCP and the retained cache for one successor.
    ///
    /// Use a fresh operation ID and a private, trusted, service-owned directory
    /// on a local filesystem. Give the same directory to the child. The directory
    /// stores one decision per ID and a temporary Unix socket. Close admission
    /// outside the coordinator and drop every application cache clone at the
    /// safe point. The application supplies a trusted executable and arguments.
    ///
    /// On refusal, resume only if the status is [`crate::Owner::Source`] and the
    /// [`Slot`] still contains the original cache.
    pub fn prepare_cached<'a>(
        &'a mut self,
        command: Command,
        op: Operation,
        budget: Duration,
        slot: &'a mut Slot,
        dir: &Path,
    ) -> io::Result<Prepared<'a>> {
        self.gate
            .observer
            .clone()
            .measure(Step::PrepareCache, move || {
                self.prepare_bundle(command, op, budget, slot, dir)
            })
    }

    fn prepare_bundle<'a>(
        &'a mut self,
        command: Command,
        op: Operation,
        budget: Duration,
        slot: &'a mut Slot,
        dir: &Path,
    ) -> io::Result<Prepared<'a>> {
        let end = wire::deadline(budget)?;
        op.validate()?;
        check_directory(dir)?;
        if slot.0.as_ref().and_then(Cache::lru_options).is_none() {
            return Err(invalid("expected an active retained Format 5 cache"));
        }
        let journal = Journal::reserve(dir, op)?;
        let path = socket_path(dir, op);
        let listener = UnixListener::bind(&path)?;
        let _cleanup = Rendezvous(path);
        let observer = self.gate.observer.clone();
        let mut tcp = observer.measure(Step::StartTransport, || {
            self.start_transport(command, op, budget, end, wire::CACHE_OFFER)
        })?;
        let peer = Peer {
            pid: tcp.child.as_ref().expect("live child").id(),
            uid: Peer::current().uid,
        };
        // Verify the cache peer before interrupting any serving worker.
        let mut stream =
            observer.measure(Step::ConnectCache, || connect(&listener, &mut tcp, peer))?;
        tcp.stage()?;
        let mut bundle = observer.measure(Step::StageCache, || {
            let wait = remaining(end)?;
            let cache = slot.0.take().expect("validated active cache");
            let parked = cache.prepare(identity(op), peer, wait).map_err(|failure| {
                slot.0 = Some(failure.cache);
                io::Error::other(failure.error)
            })?;
            let mut bundle = Prepared {
                tcp: Some(tcp),
                slot,
                parked: Some(parked),
                journal,
            };
            stream.set_write_timeout(Some(remaining(end)?))?;
            bundle
                .parked
                .as_mut()
                .expect("parked cache")
                .send(&mut stream)
                .map_err(io::Error::other)?;
            Ok::<_, io::Error>(bundle)
        })?;
        bundle
            .tcp
            .as_mut()
            .expect("prepared transport")
            .await_ready()?;
        Ok(bundle)
    }
}

impl<'a> Prepared<'a> {
    fn tcp(&self) -> &super::Prepared<'a> {
        self.tcp.as_ref().expect("prepared transport")
    }

    fn fence(&self) {
        // In particular, the transport's Drop must never reopen A once a
        // commit write might be visible, even if notification subsequently fails.
        let gate = &self.tcp().source.gate;
        gate.lock().unconfirmed(&gate.observer);
    }

    /// Inspect the paused service before recording a decision.
    pub fn status(&self) -> Report {
        self.tcp().status()
    }

    fn restore(&mut self) -> io::Result<()> {
        if let Some(parked) = self.parked.take() {
            let observer = self.tcp().source.gate.observer.clone();
            let restored = observer.measure(Step::RestoreCache, || {
                self.journal
                    .abort()
                    .and_then(|()| parked.abort().map_err(io::Error::other))
            });
            match restored {
                Ok(cache) => self.slot.0 = Some(cache),
                Err(err) => {
                    self.fence();
                    return Err(err);
                }
            }
        }
        Ok(())
    }

    /// Record ABORT and restore the original cache before reopening TCP.
    /// An error leaves admission closed for operator reconciliation.
    pub fn abort(mut self) -> io::Result<()> {
        self.restore()
    }

    /// Fence the source, sync one COMMIT record and notify the waiting child.
    ///
    /// On an error inspect the owner. Only [`crate::Owner::Source`] can resume.
    /// Once recording begins, loss of storage or notification leaves both
    /// participants fenced. Never infer abort from an unconfirmed outcome.
    pub fn commit(mut self) -> io::Result<Committed> {
        let tcp = self.tcp.as_mut().expect("prepared transport");
        tcp.begin_commit();
        tcp.source
            .gate
            .observer
            .clone()
            .measure(Step::CommitCache, || self.commit_bundle())
    }

    fn commit_bundle(mut self) -> io::Result<Committed> {
        remaining(self.tcp().end)?;
        let parked = self.parked.take().expect("parked cache");
        self.fence();
        self.tcp()
            .source
            .gate
            .observer
            .clone()
            .measure(Step::RecordCache, || {
                self.journal
                    .record(&committed(self.journal.op, parked.readiness()))
            })?;
        let result = self
            .tcp
            .take()
            .expect("prepared transport")
            .commit_transport();
        drop(parked);
        result
    }
}

impl Drop for Prepared<'_> {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

/// Committed resources are still private. The host may pause here, then
/// continue the same activation. Dropping this value cannot authorize rollback.
#[must_use = "activate both participants before admitting any request"]
pub struct Pending {
    channel: Channel,
    operation: Operation,
    listener: Option<TcpListener>,
    flow: Option<crate::Flow>,
    staged: Staged,
    end: Instant,
    #[cfg(feature = "telemetry")]
    telemetry: PendingObservation,
}

// Keep the drop hook off Pending itself so activation can move out the
// original resources. A failed activation already has its own control error.
#[cfg(feature = "telemetry")]
#[derive(Default)]
struct PendingObservation(Option<(crate::telemetry::Telemetry, Shape)>);

#[cfg(feature = "telemetry")]
impl Drop for PendingObservation {
    fn drop(&mut self) {
        if let Some((metrics, shape)) = self.0.take() {
            metrics.cache_abandoned(shape);
        }
    }
}

/// The one active successor. Rebuild application views before serving requests.
pub struct Activated {
    /// The service's original TCP resources and operation.
    pub tcp: Activation,
    /// The activated retained backing.
    pub cache: Cache,
}

impl Pending {
    #[cfg(feature = "telemetry")]
    pub(crate) fn observe(&mut self, metrics: crate::telemetry::Telemetry, shape: Shape) {
        self.telemetry.0 = Some((metrics, shape));
    }

    /// Stage both participants and verify the single committed decision.
    ///
    /// The host's `import` callback must use ShardMap's native receive contract
    /// on this authenticated stream. Pin the trusted launch, exclusive backing,
    /// exact build or separately qualified pair, namespace and codecs in advance.
    /// Never import arbitrary native data or activate inside the callback.
    /// The example shows the host's explicit safety boundary.
    ///
    /// On any error do not serve. A alone decides whether it can resume.
    pub fn receive(
        profile: u64,
        shape: Shape,
        budget: Duration,
        dir: &Path,
        expected: Profile,
        import: impl FnOnce(&mut UnixStream, Peer) -> Result<Staged, Error>,
    ) -> io::Result<Self> {
        let end = wire::deadline(budget)?;
        check_directory(dir)?;
        let ch = Channel::inherited()?;
        let launcher = ch.launcher()?;
        if launcher.uid != Peer::current().uid || launcher.pid == 0 {
            return Err(invalid("unexpected service owner"));
        }
        let op = ch.offer(profile, wire::CACHE_OFFER, end)?;
        let mut journal = File::open(journal_path(dir, op))?;
        let meta = journal.metadata()?;
        if !meta.is_file()
            || meta.uid() != launcher.uid
            || meta.mode() & 0o077 != 0
            || meta.len() != 0
        {
            return Err(invalid("decision already recorded or invalid journal"));
        }
        let mut stream = UnixStream::connect(socket_path(dir, op))?;
        authenticate_peer(&stream, launcher).map_err(io::Error::other)?;
        ch.send(op, wire::READY, end)?;
        let (listener, flow) = ch.receive(op, shape, end)?;
        stream.set_read_timeout(Some(remaining(end)?))?;
        let staged = import(&mut stream, launcher).map_err(io::Error::other)?;
        let ready = staged.readiness();
        if ready.operation != identity(op)
            || ready.recipient != Peer::current()
            || ready.memory_policy != expected.memory
            || staged.lru_options() != Some(expected.limits)
        {
            return Err(invalid("cache operation or profile mismatch"));
        }
        ch.send(op, wire::PREPARED, end)?;
        ch.expect(op, wire::COMMIT, end)?;
        let record = committed(op, ready);
        let mut bytes = vec![0; record.len()];
        journal.read_exact(&mut bytes)?;
        if bytes != record.as_bytes() || journal.read(&mut [0])? != 0 {
            return Err(invalid("commit does not match the staged participants"));
        }
        Ok(Self {
            channel: ch,
            operation: op,
            listener,
            flow,
            staged,
            end,
            #[cfg(feature = "telemetry")]
            telemetry: PendingObservation::default(),
        })
    }

    /// Read the committed identity while admission remains closed.
    pub fn operation(&self) -> Operation {
        self.operation
    }

    /// Activate the retained mapping and release both resources together.
    /// Only then send ACTIVE. A missed reply grants no permission to retry.
    pub fn activate(self) -> io::Result<Activated> {
        #[cfg(feature = "telemetry")]
        {
            let mut pending = self;
            if let Some((metrics, shape)) = pending.telemetry.0.take() {
                let active = metrics.measure(Step::ActivateCache, || pending.activate_bundle())?;
                metrics.activated(shape, active.tcp.reply_sent);
                return Ok(active);
            }
            pending.activate_bundle()
        }
        #[cfg(not(feature = "telemetry"))]
        self.activate_bundle()
    }

    fn activate_bundle(self) -> io::Result<Activated> {
        let cache = self
            .staged
            .activate(identity(self.operation))
            .map_err(io::Error::other)?;
        let reply_sent = self
            .channel
            .send(self.operation, wire::ACTIVE, self.end)
            .is_ok();
        Ok(Activated {
            tcp: Activation {
                operation: self.operation,
                listener: self.listener,
                flow: self.flow,
                reply_sent,
            },
            cache,
        })
    }
}
