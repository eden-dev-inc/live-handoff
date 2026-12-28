//! Manage one signed TCP upgrade at a time from the application's control plane.
//!
//! Authenticate callers in your service and pass their trusted identity to
//! [`Coordinator`]. The library binds the signed artifact, the warm process,
//! request routing and exclusive ownership. It opens no management listener.
//! See the [integration guide](https://github.com/eden-dev-inc/live-handoff/blob/main/docs/management.md).
//! Use the separate TLS supervisor protocol for an enrolled TLS endpoint.

mod admission;
mod artifact;

use crate::observe::{Observer, Step};
use crate::rollout::{Assignment, Group, Limits, Member, Phase, Refusal, Rollout, Status, Wave};
use crate::upgrade::Standby;
use crate::{Committed, Connections, Operation, Owner, Report, Upgrade, wire};
pub use artifact::Release;
use artifact::{Artifact, Store};
use rustix::net::{AddressFamily, SocketType, sockopt};
use std::collections::VecDeque;
use std::fmt;
use std::io::{self, Read};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Locally trusted rollout configuration. Never populate this from an upload.
#[derive(Clone, Copy)]
pub struct Policy {
    /// Which application the release must target.
    pub service: u64,
    /// Nonzero compatibility profile understood by the live service.
    pub profile: u64,
    /// Release number of the currently authorized source.
    pub serving: u64,
    /// Highest reserved attempt or transfer ID at startup. Restore from your supervisor.
    pub last_id: u64,
    /// Maximum size of a staged executable.
    pub max_bytes: u64,
    /// Raw Ed25519 public key of the build authority.
    pub public_key: [u8; 32],
    /// Observation requirements for every wave.
    pub limits: Limits,
}

/// An attempt authorized by the host. Reserve both IDs before admission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Plan {
    /// Nonzero increasing rollout ID. The next ID is reserved for final transfer.
    pub id: u64,
    /// Signed artifact metadata.
    pub release: Release,
    /// Absolute local authorization deadline, including upload and warmup.
    pub expires: Instant,
}

impl Plan {
    fn operation(self) -> Operation {
        Operation {
            id: self.id,
            profile: self.release.profile,
        }
    }

    /// The exact second operation required for transfer, if representable.
    pub fn handoff(self) -> Option<Operation> {
        Some(Operation {
            id: self.id.checked_add(1)?,
            profile: self.release.profile,
        })
    }
}

/// An operator capability. The authorizer sees the exact plan and proposed wave.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action<'a> {
    /// Admit one signed executable.
    Upload,
    /// Start one process before moving traffic.
    Prepare,
    /// Read status, assignments or history.
    Inspect,
    /// Approve this specific wave.
    Advance(&'a Wave),
    /// Freeze assignments.
    Pause,
    /// Return future work to the source.
    Rollback,
    /// Seal and commit the reserved transfer. Checked again before commitment.
    Promote,
    /// Reconcile a transfer without sending a new decision.
    Confirm,
}

/// One accepted management transition. History retains no operator or client identifiers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Change {
    /// A verified candidate occupies the staging slot.
    Uploaded,
    /// The candidate reported readiness on its private channel.
    Prepared,
    /// A new wave was authorized.
    Advanced,
    /// Assignments are frozen.
    Paused,
    /// Future requests may use the authorized source.
    RolledBack,
    /// Admission closed while outstanding requests finish.
    Sealed,
    /// The decision was sent. The source must remain retired.
    Committed,
    /// The same process acknowledged the transfer.
    Confirmed,
}

/// One entry in the process-local history.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Event {
    /// Authorized attempt.
    pub plan: Plan,
    /// Observed transition.
    pub change: Change,
    /// Wave at this transition.
    pub wave: u64,
    /// Local time of the observation.
    pub at: Instant,
}

/// Health, progress and ownership for one operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Snapshot {
    /// Exact signed release and deployment identity.
    pub plan: Plan,
    /// True while the candidate is ready for dispatch or staging.
    pub prepared: bool,
    /// Current owner of the transport. An unconfirmed decision never allows rollback.
    pub owner: Owner,
    /// Per-handler measurements, assignment counts and health windows.
    pub routing: Status,
}

/// Refusal or local failure of a management operation.
#[derive(Debug)]
pub enum Error {
    /// The caller lacks authority for this exact action and plan.
    Denied,
    /// No matching deployment, wrong expected wave, or an old or exhausted ID.
    Stale,
    /// Another attempt, a live member or an ownership decision prevents replacement.
    Busy,
    /// The command cannot run in the current state.
    State,
    /// Invalid local policy, service, profile, version or size.
    Policy,
    /// Staging requires a private service-owned directory.
    Directory,
    /// Invalid signature on the release metadata.
    Signature,
    /// The executable did not match the signed release.
    Content,
    /// A request assignment, health or transfer gate refused the transition.
    Rollout(Refusal),
    /// Local storage, startup, worker or transfer failure. Consult status before recovery.
    Io(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "managed upgrade failed: {self:?}")
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Rollout(err) => Some(err),
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<Refusal> for Error {
    fn from(value: Refusal) -> Self {
        Self::Rollout(value)
    }
}

impl From<io::Error> for Error {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

/// Result of a management call.
pub type Result<T> = std::result::Result<T, Error>;

type Authorizer<P> = dyn Fn(&P, Plan, Action<'_>) -> bool + Send + Sync;

struct Attempt {
    plan: Plan,
    routing: Arc<Rollout>,
    candidate: Candidate,
}

// The controller can never retain both a launchable file and a running worker.
enum Candidate {
    Uploaded(Artifact),
    Warm(Standby),
    Transferred(Committed),
    Empty,
}

impl Attempt {
    fn snapshot(&self) -> Snapshot {
        let routing = self.routing.status();
        let owner = match routing.phase {
            Phase::Promoted(_) => Owner::Successor,
            Phase::Promoting(_) | Phase::Unconfirmed(_) => Owner::Unconfirmed,
            _ => Owner::Source,
        };
        Snapshot {
            plan: self.plan,
            prepared: matches!(self.candidate, Candidate::Warm(_))
                && matches!(
                    routing.phase,
                    Phase::Ready | Phase::Rolling | Phase::Paused | Phase::Sealed
                ),
            owner,
            routing,
        }
    }

    // Outstanding source traffic must never delay collection of an unused
    // upload or a candidate whose last pinned exchange has finished.
    fn collect(&mut self) {
        let status = self.routing.status();
        if matches!(
            status.phase,
            Phase::Expired | Phase::RolledBack | Phase::Fenced
        ) && (!matches!(self.candidate, Candidate::Warm(_))
            || status.in_flight == 0
            || !self.routing.candidate_busy())
        {
            self.candidate = Candidate::Empty;
        }
    }
}

/// A connection acceptor can register new peers while management waits on
/// readiness. It cannot authorize a wave or change transport ownership.
#[derive(Clone)]
pub struct Acceptor(Arc<Rollout>);

impl Acceptor {
    /// Register one new peer using a group from trusted host policy.
    pub fn register(&self, group: Option<Group>) -> Result<Member> {
        Ok(self.0.register(group)?)
    }
}

/// One service's management plane. Serialize commands on one task. Dispatch
/// traffic through independent [`Member`] handles, never through a control lock.
/// Keep the coordinator alive until all work and child supervision are settled.
pub struct Coordinator<P: ?Sized> {
    policy: Policy,
    authorize: Box<Authorizer<P>>,
    current: Option<Attempt>,
    history: VecDeque<Event>,
    observer: Observer,
    store: Store,
}

impl<P: ?Sized> Coordinator<P> {
    /// Use an existing, private, service-owned staging directory on a trusted
    /// filesystem. A second coordinator cannot lock the same directory.
    /// Supply a local authorization decision for every management action.
    pub fn new(
        policy: Policy,
        directory: impl AsRef<Path>,
        authorize: impl Fn(&P, Plan, Action<'_>) -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        if policy.service == 0 || policy.profile == 0 || policy.max_bytes == 0 {
            return Err(Error::Policy);
        }
        Ok(Self {
            policy,
            authorize: Box::new(authorize),
            current: None,
            history: VecDeque::new(),
            observer: Observer::default(),
            store: Store::open(directory.as_ref())?,
        })
    }

    /// Attach the same optional metrics and logging handle used by the service.
    #[cfg(feature = "telemetry")]
    pub fn with_telemetry(mut self, metrics: &crate::telemetry::Telemetry) -> Self {
        self.observer = Observer(Some(metrics.clone()));
        self
    }

    fn check(&self, who: &P, plan: Plan, action: Action<'_>) -> Result<()> {
        (self.authorize)(who, plan, action)
            .then_some(())
            .ok_or(Error::Denied)
    }

    fn get(&self, id: u64) -> Result<&Attempt> {
        self.current
            .as_ref()
            .filter(|a| a.plan.id == id)
            .ok_or(Error::Stale)
    }

    fn access(&self, who: &P, id: u64, action: Action<'_>) -> Result<&Attempt> {
        let a = self.get(id)?;
        self.check(who, a.plan, action)?;
        Ok(a)
    }

    fn record(&mut self, change: Change) {
        let a = self.current.as_ref().expect("accepted attempt");
        if self.history.len() == 64 {
            self.history.pop_front();
        }
        self.history.push_back(Event {
            plan: a.plan,
            change,
            wave: a.routing.status().wave,
            at: Instant::now(),
        });
    }

    /// Admit a framed, deadline-bounded reader. The signature covers the release
    /// and its digest. Neither a trusted path nor a key is accepted from the client.
    /// On rollback, drop the previous attempt's members before uploading again.
    pub fn upload(
        &mut self,
        who: &P,
        plan: Plan,
        signature: &[u8; 64],
        binary: impl Read,
    ) -> Result<()> {
        self.observer.clone().measure(Step::ManageUpload, || {
            self.check(who, plan, Action::Upload)?;
            let release = plan.release;
            let handoff = plan.handoff().ok_or(Error::Stale)?;
            if !admission::allows(
                self.policy.last_id,
                plan.id,
                self.policy.serving,
                release.version,
            ) {
                return Err(Error::Stale);
            }
            if release.service != self.policy.service
                || release.profile != self.policy.profile
                || release.bytes == 0
                || release.bytes > self.policy.max_bytes
            {
                return Err(Error::Policy);
            }
            if let Some(a) = &mut self.current {
                a.collect();
                // Check detached acceptors *before* taking the final roster
                // snapshot. No other handle can enroll a member after this.
                if Arc::strong_count(&a.routing) != 1 {
                    return Err(Error::Busy);
                }
                let status = a.routing.status();
                if !matches!(status.phase, Phase::Expired | Phase::RolledBack) || status.live != 0 {
                    return Err(Error::Busy);
                }
            }
            release.verify(&self.policy.public_key, signature)?;
            let routing = Rollout::observed(
                plan.operation(),
                plan.expires,
                self.policy.limits,
                self.observer.clone(),
            )?;
            let artifact = self.store.stage(release, binary)?;
            self.check(who, plan, Action::Upload)?;
            wire::remaining(plan.expires)?;
            self.policy.last_id = handoff.id;
            self.current = Some(Attempt {
                plan,
                routing: Arc::new(routing),
                candidate: Candidate::Uploaded(artifact),
            });
            self.record(Change::Uploaded);
            Ok(())
        })
    }

    /// Register an authenticated peer in the trusted data plane. Keep its
    /// member across warmup and waves. There is no management callback on I/O.
    pub fn register(&self, id: u64, group: Option<Group>) -> Result<Member> {
        Ok(self.get(id)?.routing.register(group)?)
    }

    /// Give an independent accept loop registration access for this attempt.
    /// Drop all acceptors and members before replacing a rolled-back attempt.
    pub fn acceptor(&self, id: u64) -> Result<Acceptor> {
        Ok(Acceptor(self.get(id)?.routing.clone()))
    }

    /// Prepare the exact executable with a private control channel on stdin
    /// and an application-owned duplex channel on stdout. The returned stream
    /// carries only host-defined request dispatch. Set timeouts before using it.
    /// The same child waits for final transfer via [`crate::Activation::receive`].
    pub fn prepare(&mut self, who: &P, id: u64, budget: Duration) -> Result<UnixStream> {
        self.observer.clone().measure(Step::ManagePrepare, || {
            let a = self.access(who, id, Action::Prepare)?;
            let end = wire::deadline(budget)?.min(a.plan.expires);
            let op = a.plan.handoff().ok_or(Error::Stale)?;
            let Candidate::Uploaded(artifact) = &a.candidate else {
                return Err(Error::State);
            };
            if a.routing.status().phase != Phase::Ready {
                return Err(Error::State);
            }
            wire::remaining(end)?;
            let (mut command, _executable) = artifact.command(&a.plan.release)?;
            let (client, worker) = UnixStream::pair()?;
            command.stdout(Stdio::from(OwnedFd::from(worker)));
            self.check(who, a.plan, Action::Prepare)?;
            // Once a child may have seen the operation, a retry needs new IDs.
            let outcome = Standby::launch(command, op, wire::OFFER, end)
                .map_err(Error::Io)
                .and_then(|standby| {
                    self.check(who, a.plan, Action::Prepare)?;
                    wire::remaining(end)?;
                    Ok(standby)
                });
            let a = self.current.as_mut().expect("matched attempt");
            match outcome {
                Ok(standby) => a.candidate = Candidate::Warm(standby),
                Err(error) => {
                    a.candidate = Candidate::Empty;
                    if a.routing.rollback().is_ok() {
                        self.record(Change::RolledBack);
                    }
                    return Err(error);
                }
            }
            self.record(Change::Prepared);
            Ok(client)
        })
    }

    /// Inspect the health windows, progress and transport owner. Poll when
    /// idle to reap an expired candidate after outstanding exchanges finish.
    pub fn status(&mut self, who: &P, id: u64) -> Result<Snapshot> {
        self.observer.clone().measure(Step::ManageInspect, || {
            self.access(who, id, Action::Inspect)?;
            let a = self.current.as_mut().expect("matched attempt");
            if let Candidate::Warm(worker) = &mut a.candidate
                && matches!(
                    a.routing.status().phase,
                    Phase::Ready | Phase::Rolling | Phase::Paused | Phase::Sealed
                )
                && !worker.running()?
            {
                a.routing.candidate_exited();
            }
            a.collect();
            Ok(a.snapshot())
        })
    }

    /// Return up to 64 accepted transitions, filtered by current read permission.
    pub fn history(&self, who: &P) -> Vec<Event> {
        self.observer.measure_value(Step::ManageInspect, || {
            self.history
                .iter()
                .copied()
                .filter(|event| (self.authorize)(who, event.plan, Action::Inspect))
                .collect()
        })
    }

    /// Inspect current assignments or preview one proposed selection without moving traffic.
    pub fn assignments(&self, who: &P, id: u64, preview: Option<&Wave>) -> Result<Vec<Assignment>> {
        self.observer.measure(Step::ManageInspect, || {
            let a = self.access(who, id, Action::Inspect)?;
            match preview {
                Some(wave) => Ok(a.routing.preview(wave)?),
                None => Ok(a.routing.assignments()),
            }
        })
    }

    /// Expand an approved wave. Supply the current wave number from status
    /// (zero initially) so a retried command cannot reset a health window.
    pub fn advance(&mut self, who: &P, id: u64, expected_wave: u64, wave: &Wave) -> Result<()> {
        self.observer.clone().measure(Step::ManageAdvance, || {
            let a = self.access(who, id, Action::Advance(wave))?;
            let status = a.routing.status();
            if status.wave != expected_wave {
                return Err(Error::Stale);
            }
            if !matches!(status.phase, Phase::Ready | Phase::Rolling | Phase::Paused) {
                return Err(Error::State);
            }
            let a = self.current.as_mut().expect("matched attempt");
            let Candidate::Warm(worker) = &mut a.candidate else {
                return Err(Error::State);
            };
            if !worker.running()? {
                a.routing.candidate_exited();
                return Err(Error::State);
            }
            a.routing.advance(wave)?;
            self.record(Change::Advanced);
            Ok(())
        })
    }

    /// Freeze assignments without interrupting an exchange.
    pub fn pause(&mut self, who: &P, id: u64) -> Result<()> {
        self.observer.clone().measure(Step::ManagePause, || {
            self.access(who, id, Action::Pause)?.routing.pause()?;
            self.record(Change::Paused);
            Ok(())
        })
    }

    /// Return future requests to an independently authorized source before
    /// commitment. Poll [`Self::status`] after outstanding exchanges finish.
    pub fn rollback(&mut self, who: &P, id: u64) -> Result<()> {
        self.observer.clone().measure(Step::ManageRollback, || {
            self.access(who, id, Action::Rollback)?.routing.rollback()?;
            self.current.as_mut().expect("matched attempt").collect();
            self.record(Change::RolledBack);
            Ok(())
        })
    }

    /// Construct the transport gate for this service with the same instrumentation.
    pub fn upgrade(&self, policy: impl Into<Connections>) -> Upgrade {
        Upgrade::observed(policy.into(), self.observer.clone())
    }

    /// Seal a healthy full wave and transfer the supplied TCP resources to
    /// the warm process. An in-flight refusal leaves admission sealed. Wait
    /// for the pinned exchanges and retry this call or roll back.
    ///
    /// A successful return is binding and initially unconfirmed. Follow with
    /// [`Self::confirm`]. On pre-commit staging failure check both owners and
    /// retrieve parked workers with [`Upgrade::resume`] before serving again.
    pub fn promote(
        &mut self,
        who: &P,
        id: u64,
        source: &mut Upgrade,
        budget: Duration,
    ) -> Result<()> {
        self.observer.clone().measure(Step::ManagePromote, || {
            let a = self.access(who, id, Action::Promote)?;
            let end = wire::deadline(budget)?.min(a.plan.expires);
            let op = a.plan.handoff().ok_or(Error::Stale)?;
            let prior = source.status();
            if prior.owner != Owner::Source || prior.operation.is_some_and(|old| old >= op.id) {
                return Err(Error::State);
            }
            if a.routing.status().phase != Phase::Sealed {
                a.routing.seal()?;
                self.record(Change::Sealed);
            }
            let a = self.current.as_mut().expect("matched attempt");
            if a.routing.status().in_flight != 0 {
                return Err(Error::Rollout(Refusal::InFlight));
            }
            let Candidate::Warm(standby) = std::mem::replace(&mut a.candidate, Candidate::Empty)
            else {
                a.routing.fence();
                return Err(Error::State);
            };
            let decision = (|| {
                let ready = standby.stage(source, end)?;
                if !(self.authorize)(who, a.plan, Action::Promote) {
                    return Err(Error::Denied);
                }
                a.routing.promote(op)?;
                Ok(ready.commit()?)
            })();
            match decision {
                Ok(committed) => {
                    a.candidate = Candidate::Transferred(committed);
                    a.routing.confirm(op, Owner::Unconfirmed)?;
                    self.record(Change::Committed);
                    Ok(())
                }
                Err(err) => {
                    // Only failed staging or a failed pre-decision send can reach
                    // this branch. Prepared has already aborted the child.
                    if source.status().owner != Owner::Source {
                        a.routing.fence();
                    } else {
                        match a.routing.status().phase {
                            Phase::Promoting(_) => a.routing.confirm(op, Owner::Source)?,
                            _ => a.routing.rollback()?,
                        }
                        self.record(Change::RolledBack);
                    }
                    Err(err)
                }
            }
        })
    }

    /// Read the matching acknowledgement. On timeout only repeat this query.
    /// The source stays fenced even if the child exits without acknowledging.
    pub fn confirm(&mut self, who: &P, id: u64, budget: Duration) -> Result<Report> {
        self.observer.clone().measure(Step::ManageConfirm, || {
            self.access(who, id, Action::Confirm)?;
            let a = self.current.as_mut().expect("matched attempt");
            let Candidate::Transferred(committed) = &mut a.candidate else {
                return Err(Error::State);
            };
            let report = committed.confirm(budget)?;
            if let Phase::Unconfirmed(op) = a.routing.status().phase {
                if report.operation != Some(op.id)
                    || report.owner != Owner::Successor
                    || report.unresolved != 0
                {
                    return Err(Error::State);
                }
                a.routing.confirm(op, Owner::Successor)?;
                self.record(Change::Confirmed);
            }
            Ok(report)
        })
    }

    /// Transfer local process supervision to the host after confirmation.
    /// The caller must reap this child. No further deployment can use this source.
    pub fn take_child(&mut self, id: u64) -> Result<Child> {
        if self.get(id)?.snapshot().owner != Owner::Successor {
            return Err(Error::State);
        }
        let a = self.current.as_mut().expect("matched attempt");
        match std::mem::replace(&mut a.candidate, Candidate::Empty) {
            Candidate::Transferred(transfer) => Ok(transfer.child),
            _ => Err(Error::State),
        }
    }

    /// Give the local supervisor access to the child for liveness checks and
    /// reaping, even after a lost acknowledgement. Exit cannot restore the source.
    pub fn child(&mut self, id: u64) -> Result<&mut Child> {
        self.get(id)?;
        match &mut self.current.as_mut().expect("matched attempt").candidate {
            Candidate::Transferred(transfer) => Ok(&mut transfer.child),
            _ => Err(Error::State),
        }
    }

    /// Close admission immediately when the local host loses authority.
    /// An existing commit stays binding and can still be confirmed.
    pub fn fence(&mut self) {
        if let Some(a) = &mut self.current {
            a.routing.fence();
            a.collect();
        }
    }
}

impl<P: ?Sized> Drop for Coordinator<P> {
    fn drop(&mut self) {
        if let Some(a) = &self.current {
            a.routing.fence();
        }
    }
}

/// Obtain the private application dispatch stream in a managed candidate.
/// Reserve stdout for this channel and send diagnostics to stderr. Start a
/// bounded handler and then call [`crate::Activation::receive`] on stdin.
/// Stop dispatch before serving transferred sockets. Never replay a request.
pub fn candidate_channel() -> io::Result<UnixStream> {
    let fd = io::stdout().as_fd().try_clone_to_owned()?;
    if sockopt::socket_domain(&fd)? != AddressFamily::UNIX
        || sockopt::socket_type(&fd)? != SocketType::STREAM
    {
        return Err(io::Error::other("expected a private candidate stream"));
    }
    Ok(UnixStream::from(fd))
}
