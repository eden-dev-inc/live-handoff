//! Progressive handler selection for cooperating applications.
//!
//! A owns all sockets and effects during the rollout. Register one [`Member`]
//! per authenticated connection. Call [`Member::begin`] once per exchange and
//! keep its [`Request`] until the result is known. No lock spans handler code,
//! a network operation or a wait for another client. Poll [`Rollout::status`]
//! for expiry and health when idle. The host owns authorization and timeouts.
//!
//! Only the final [`Rollout::seal`] closes admission across connections.
//! Use the existing ownership protocol for transfer. A wave cannot transfer
//! a socket, start an executable, grant access or confirm a new owner.

mod confirmation;
mod health;
mod identity;
mod promotion;
mod routing;
#[cfg(test)]
mod tests;
use confirmation::Decision;
use health::Observations;
pub use health::{Health, Limits, Stats};

use crate::observe::{Observer, Step};
use crate::{Operation, Owner};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

/// Build selected for an exchange. During coexistence A owns both transports.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "telemetry", derive(fast_telemetry::DeriveLabel))]
#[cfg_attr(feature = "telemetry", label_name = "handler")]
pub enum Handler {
    /// The original application (A).
    Source,
    /// The approved replacement application (B).
    Candidate,
}

/// The host's single final result for a request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// One successful exchange.
    Success,
    /// A known failure. Never retry an ambiguous effect.
    Failed,
}

/// A rollout-scoped live identifier. A new connection gets a new identifier.
/// Treat it as a selector only. It conveys no authorization.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ConnectionId(u128);

impl fmt::Display for ConnectionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

/// A host-verified cohort. Derive this from authenticated local policy, never
/// directly from a client-supplied field.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Group(pub u64);

/// Each wave adds to previous selections. Use [`Rollout::rollback`] to exit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Wave {
    /// Select all current and future connections at their next request.
    BlueGreen,
    /// Raise the sticky percentage to 1–100. One hundred selects all.
    Canary(u8),
    /// Strangler Fig for specific live connections. Refuse the whole wave if
    /// any ID is unknown. Disconnection ends that selection.
    Connections(BTreeSet<ConnectionId>),
    /// Strangler Fig for one verified group, including later arrivals.
    Group(Group),
}

/// Current stage in a single authorized rollout.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    /// No wave has started. Every request goes to A.
    Ready,
    /// The approved wave can select B on the next request.
    Rolling,
    /// Keep previous assignments. New clients stay on A.
    Paused,
    /// No new work. Let outstanding requests finish before final transfer.
    Sealed,
    /// Approval expired during preparation. Abort staging before rollback.
    SealedExpired,
    /// An external transfer may be underway. Both local paths are closed.
    Promoting(Operation),
    /// A cannot resume. Only a matching confirmation from B can finish.
    Unconfirmed(Operation),
    /// The host confirmed exclusive B ownership. Retire the dispatcher.
    Promoted(Operation),
    /// A handles future requests subject to host authorization.
    RolledBack,
    /// Time ran out before promotion. Only eligible A can take new work.
    Expired,
    /// The host could no longer prove authorization. No local admission.
    Fenced,
}

/// Why the requested transition was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    /// Bad operation, expiry or observation limits.
    Configuration,
    /// Empty, shrinking, invalid or stale selection.
    Selection,
    /// The current stage does not allow this transition.
    Phase(Phase),
    /// The latest observed candidate traffic cannot justify expansion.
    Health(Health),
    /// Final ownership requires all clients, including future arrivals.
    PartialWave,
    /// At least one admitted request has yet to finish.
    InFlight,
    /// The handoff ID or compatibility profile does not match.
    Operation,
    /// This connection has left or its last outcome is unknown.
    Disconnected,
    /// The monotonic ID space has been exhausted.
    Exhausted,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "rollout refused: {self:?}")
    }
}

impl std::error::Error for Refusal {}

/// One entry in a sorted snapshot or preview.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Assignment {
    /// Unique for this connection in this operation.
    pub id: ConnectionId,
    /// Optional group recorded at admission.
    pub group: Option<Group>,
    /// Handler of the current or most recent request. Initially A.
    pub current: Handler,
    /// Whether the current assignment is serving an exchange.
    pub in_flight: bool,
    /// Next handler under the inspected policy, absent if admission is closed.
    pub next: Option<Handler>,
}

/// In-memory observations. Per-handler totals include earlier waves.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Status {
    /// Current stage after checking the clock.
    pub phase: Phase,
    /// Number of operator advances.
    pub wave: u64,
    /// Registered connections.
    pub live: usize,
    /// Exchanges still on their starting handler.
    pub in_flight: usize,
    /// Completed source exchanges.
    pub source: Stats,
    /// Completed candidate exchanges.
    pub candidate: Stats,
    /// Eligibility for another wave or final promotion.
    pub health: Health,
    /// B observations for the last full window of this wave.
    pub previous: Option<Stats>,
    /// B observations in the current partial window.
    pub current: Stats,
}

/// The only rollout controller. Share it with the host's operator interface.
/// Construct it only after verifying both builds and their compatibility.
pub struct Rollout {
    state: Arc<Mutex<State>>,
}

/// A single logical client. Drop it when the transport closes. Reconnecting
/// requires a fresh registration, even if the identity or address is the same.
pub struct Member {
    state: Arc<Mutex<State>>,
    #[cfg(feature = "telemetry")]
    metrics: Option<crate::telemetry::Telemetry>,
    id: ConnectionId,
}

/// A pinned exchange. Complete it once with [`Request::finish`]. Abandonment
/// records failure and removes this member. The host must close its transport.
#[must_use = "finish the request or close the affected connection"]
pub struct Request<'a> {
    member: &'a mut Member,
    handler: Handler,
    started: Instant,
    wave: u64,
    finished: bool,
}

struct Client {
    group: Option<Group>,
    bucket: u8,
    by_id: bool,
    current: Handler,
    busy: bool,
}

struct State {
    observer: Observer,
    operation: Operation,
    expires: Instant,
    phase: Phase,
    wave: u64,
    serial: u64,
    clients: BTreeMap<ConnectionId, Client>,
    groups: BTreeSet<Group>,
    percent: u8,
    in_flight: usize,
    source: Stats,
    candidate: Stats,
    observations: Observations,
    #[cfg(feature = "telemetry")]
    observed_health: Health,
}

fn lock(shared: &Mutex<State>) -> MutexGuard<'_, State> {
    match shared.lock() {
        Ok(state) => state,
        Err(poisoned) => {
            let mut state = poisoned.into_inner();
            state.transition(Phase::Fenced);
            state
        }
    }
}

impl State {
    fn transition(&mut self, phase: Phase) {
        #[cfg(feature = "telemetry")]
        if self.phase != phase
            && let Some(metrics) = &self.observer.0
        {
            metrics.transition(phase, self.observations.health());
        }
        self.phase = phase;
    }

    fn refused(&self, _reason: &Refusal) {
        #[cfg(feature = "telemetry")]
        if let Some(metrics) = &self.observer.0 {
            metrics.refused(*_reason);
        }
    }

    // Take the time under the same lock as the decision. Waiting for the
    // coordinator must never extend an expired assignment.
    fn refresh(&mut self) -> Instant {
        let now = Instant::now();
        match self.phase {
            Phase::Ready | Phase::Rolling | Phase::Paused if now >= self.expires => {
                self.transition(Phase::Expired);
            }
            Phase::Sealed if now >= self.expires => self.transition(Phase::SealedExpired),
            Phase::Rolling | Phase::Paused | Phase::Sealed => {
                self.observations.rotate(now);
                self.check_limits();
            }
            _ => {}
        }
        now
    }

    #[cfg(feature = "telemetry")]
    fn observe_health(&mut self, health: Health) {
        if self.observed_health != health
            && let Some(metrics) = &self.observer.0
        {
            self.observed_health = health;
            metrics.health(health);
        }
    }

    fn check_limits(&mut self) {
        let health = self.observations.health();
        #[cfg(feature = "telemetry")]
        self.observe_health(health);
        if self.phase == Phase::Rolling && !matches!(health, Health::Healthy | Health::WarmingUp) {
            self.transition(Phase::Paused);
        }
    }

    fn healthy(&self) -> Result<(), Refusal> {
        match self.observations.health() {
            Health::Healthy => Ok(()),
            reason => Err(Refusal::Health(reason)),
        }
    }

    // None seals the current full wave. Only a subsequent call with a
    // separate authorized operation may start the ownership transfer.
    fn transfer(&mut self, handoff: Option<Operation>) -> Result<(), Refusal> {
        use promotion::{Action, Stage};
        let now = self.refresh();
        let stage = match (self.phase, handoff) {
            (Phase::Rolling, None) => Stage::Seal,
            (Phase::Sealed, Some(_)) => Stage::Promote,
            _ => Stage::Refuse,
        };
        let health = self.observations.health();
        let eligible = handoff.is_some_and(|op| {
            identity::decide(
                identity::Rule::Newer,
                self.operation.id,
                self.operation.profile,
                op.id,
                op.profile,
            )
        });
        let next = match promotion::decide(
            stage,
            now < self.expires,
            self.percent == 100,
            self.in_flight == 0,
            health == Health::Healthy,
            eligible,
        ) {
            Action::WrongPhase => return Err(Refusal::Phase(self.phase)),
            Action::PartialWave => return Err(Refusal::PartialWave),
            Action::InFlight => return Err(Refusal::InFlight),
            Action::Unhealthy => return Err(Refusal::Health(health)),
            Action::WrongOperation => return Err(Refusal::Operation),
            Action::Seal => Phase::Sealed,
            Action::Promote => Phase::Promoting(handoff.ok_or(Refusal::Operation)?),
        };
        self.transition(next);
        Ok(())
    }

    // Preview computes the next boundary without changing the current request.
    // Only admission passes the actual busy flag.
    fn route(
        &self,
        client: &Client,
        busy: bool,
        preview: Option<(ConnectionId, &Wave)>,
    ) -> Result<Handler, Refusal> {
        use routing::{Action, Mode};
        let mode = match (preview, self.phase) {
            (Some(_), _) | (_, Phase::Rolling) => Mode::Rolling,
            (_, Phase::Ready | Phase::RolledBack | Phase::Expired) => Mode::Source,
            (_, Phase::Paused) => Mode::Paused,
            _ => Mode::Closed,
        };
        let mut by_id = client.by_id;
        let mut in_bucket = client.bucket < self.percent;
        let mut in_group = false;
        if let Some((id, wave)) = preview {
            match wave {
                Wave::BlueGreen => in_bucket = true,
                Wave::Canary(n) => in_bucket |= client.bucket < *n,
                Wave::Group(group) => in_group = client.group == Some(*group),
                Wave::Connections(ids) => by_id |= ids.contains(&id),
            }
        }
        // Preserve the short circuit before looking up group membership.
        if !busy && matches!(mode, Mode::Rolling) && !by_id && !in_bucket && !in_group {
            in_group = client
                .group
                .is_some_and(|group| self.groups.contains(&group));
        }
        match routing::decide(mode, busy, by_id, in_bucket, in_group) {
            Action::Busy => Err(Refusal::InFlight),
            Action::Closed => Err(Refusal::Phase(self.phase)),
            Action::Source => Ok(Handler::Source),
            Action::Keep => Ok(client.current),
            Action::Candidate => Ok(Handler::Candidate),
        }
    }

    fn admit(&self, id: ConnectionId) -> Result<Handler, Refusal> {
        let client = self.clients.get(&id).ok_or(Refusal::Disconnected)?;
        self.route(client, client.busy, None)
    }

    fn selectable(&self, wave: &Wave) -> Result<(), Refusal> {
        if !matches!(self.phase, Phase::Ready | Phase::Rolling | Phase::Paused) {
            return Err(Refusal::Phase(self.phase));
        }
        let valid = match wave {
            Wave::Canary(n) => (1..=100).contains(n) && *n >= self.percent,
            Wave::Connections(ids) => {
                !ids.is_empty() && ids.iter().all(|id| self.clients.contains_key(id))
            }
            Wave::BlueGreen | Wave::Group(_) => true,
        };
        valid.then_some(()).ok_or(Refusal::Selection)
    }

    fn roster(&self, wave: Option<&Wave>) -> Vec<Assignment> {
        self.clients
            .iter()
            .map(|(&id, client)| {
                let next = self.route(client, false, wave.map(|w| (id, w))).ok();
                Assignment {
                    id,
                    group: client.group,
                    current: client.current,
                    in_flight: client.busy,
                    next,
                }
            })
            .collect()
    }
}

impl Rollout {
    fn control<T>(
        &self,
        step: Step,
        action: impl FnOnce(&mut State) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        let mut s = lock(&self.state);
        let observer = s.observer.clone();
        observer
            .measure(step, || action(&mut s))
            .inspect_err(|err| s.refused(err))
    }

    /// Start with A only. Supply a fresh increasing operation ID, the shared
    /// nonzero profile and an independent monotonic authorization expiry.
    /// Choose a positive window shorter than the authorization, a positive
    /// sample count, a positive latency and an error limit below 10,000 bps.
    pub fn new(operation: Operation, expires: Instant, limits: Limits) -> Result<Self, Refusal> {
        Self::observed(operation, expires, limits, Observer::default())
    }

    pub(crate) fn observed(
        operation: Operation,
        expires: Instant,
        limits: Limits,
        observer: Observer,
    ) -> Result<Self, Refusal> {
        let now = Instant::now();
        if operation.validate().is_err()
            || !limits.valid()
            || expires.saturating_duration_since(now) <= limits.window
        {
            return Err(Refusal::Configuration);
        }
        let state = State {
            observer,
            operation,
            expires,
            phase: Phase::Ready,
            wave: 0,
            serial: 0,
            clients: BTreeMap::new(),
            groups: BTreeSet::new(),
            percent: 0,
            in_flight: 0,
            source: Stats::default(),
            candidate: Stats::default(),
            observations: Observations::new(limits, now),
            #[cfg(feature = "telemetry")]
            observed_health: Health::WarmingUp,
        };
        Ok(Self {
            state: Arc::new(Mutex::new(state)),
        })
    }

    /// Enroll a live connection. Future arrivals follow the active canary and
    /// group policies unless paused. The host separately authorizes admission.
    pub fn register(&self, group: Option<Group>) -> Result<Member, Refusal> {
        self.control(Step::Register, |s| {
            s.refresh();
            if !matches!(
                s.phase,
                Phase::Ready | Phase::Rolling | Phase::Paused | Phase::RolledBack | Phase::Expired
            ) {
                return Err(Refusal::Phase(s.phase));
            }
            s.serial = s.serial.checked_add(1).ok_or(Refusal::Exhausted)?;
            let id = ConnectionId((u128::from(s.operation.id) << 64) | u128::from(s.serial));
            // 37 is coprime to 100. Each block of 100 successive enrollments
            // covers every bucket once and raising a percentage never reshuffles.
            let bucket = ((s.serial % 100 * 37 + s.operation.id % 100) % 100) as u8;
            s.clients.insert(
                id,
                Client {
                    group,
                    bucket,
                    by_id: false,
                    current: Handler::Source,
                    busy: false,
                },
            );
            Ok(Member {
                state: self.state.clone(),
                #[cfg(feature = "telemetry")]
                metrics: s.observer.0.clone(),
                id,
            })
        })
    }

    /// Inspect current totals and health. This never grants a new wave.
    pub fn status(&self) -> Status {
        let mut s = lock(&self.state);
        s.refresh();
        Status {
            phase: s.phase,
            wave: s.wave,
            live: s.clients.len(),
            in_flight: s.in_flight,
            source: s.source,
            candidate: s.candidate,
            health: s.observations.health(),
            previous: s.observations.previous,
            current: s.observations.current,
        }
    }

    /// Compare active handlers with the next assignments. A different next
    /// handler while busy means a transition is pending at a boundary.
    pub fn assignments(&self) -> Vec<Assignment> {
        let mut s = lock(&self.state);
        s.refresh();
        s.roster(None)
    }

    // Called only after admission to B has closed. A can keep serving while
    // the supervisor waits for previously pinned B work to finish.
    #[cfg(feature = "management")]
    pub(crate) fn candidate_busy(&self) -> bool {
        lock(&self.state)
            .clients
            .values()
            .any(|client| client.busy && client.current == Handler::Candidate)
    }

    // Check the clock and phase under the same lock as the decision. A late
    // observation of B's exit cannot fence an already restored source.
    #[cfg(feature = "management")]
    pub(crate) fn candidate_exited(&self) {
        let mut s = lock(&self.state);
        s.refresh();
        if matches!(
            s.phase,
            Phase::Ready | Phase::Rolling | Phase::Paused | Phase::Sealed
        ) {
            s.transition(Phase::Fenced);
        }
    }

    /// Preview a selection without authorizing it. An advance rechecks the
    /// live IDs, clock and health, even if this preview just succeeded.
    pub fn preview(&self, wave: &Wave) -> Result<Vec<Assignment>, Refusal> {
        self.control(Step::Preview, |s| {
            s.refresh();
            s.selectable(wave)?;
            Ok(s.roster(Some(wave)))
        })
    }

    /// Authorize a wave or resume a paused one. Only the first wave can start
    /// without evidence. Existing requests retain their original handlers.
    pub fn advance(&self, wave: &Wave) -> Result<(), Refusal> {
        self.control(Step::Advance, |s| {
            let now = s.refresh();
            s.selectable(wave)?;
            if s.phase != Phase::Ready {
                s.healthy()?;
            }
            let index = s.wave.checked_add(1).ok_or(Refusal::Exhausted)?;
            match wave {
                Wave::BlueGreen => s.percent = 100,
                Wave::Canary(n) => s.percent = *n,
                Wave::Group(group) => {
                    s.groups.insert(*group);
                }
                Wave::Connections(ids) => {
                    for id in ids {
                        s.clients
                            .get_mut(id)
                            .expect("all IDs validated under lock")
                            .by_id = true;
                    }
                }
            }
            s.observations.reset(now);
            s.transition(Phase::Rolling);
            #[cfg(feature = "telemetry")]
            s.observe_health(Health::WarmingUp);
            s.wave = index;
            #[cfg(feature = "telemetry")]
            if let Some(metrics) = &s.observer.0 {
                metrics.wave(wave);
            }
            Ok(())
        })
    }

    /// Freeze actual assignments, including any pending first move to B.
    /// A subsequent healthy operator advance is required to unfreeze them.
    pub fn pause(&self) -> Result<(), Refusal> {
        self.control(Step::Pause, |s| {
            s.refresh();
            if !matches!(s.phase, Phase::Rolling | Phase::Paused) {
                return Err(Refusal::Phase(s.phase));
            }
            s.transition(Phase::Paused);
            Ok(())
        })
    }

    /// End the rollout before external transfer. Abort any staged handoff
    /// first. Let in-flight requests finish once. Only an independently
    /// authorized A may serve new work.
    pub fn rollback(&self) -> Result<(), Refusal> {
        self.control(Step::Rollback, |s| {
            s.refresh();
            if !matches!(
                s.phase,
                Phase::Ready
                    | Phase::Rolling
                    | Phase::Paused
                    | Phase::Sealed
                    | Phase::SealedExpired
            ) {
                return Err(Refusal::Phase(s.phase));
            }
            s.transition(Phase::RolledBack);
            Ok(())
        })
    }

    /// Stop local admission on loss of authorization. Preserve any existing
    /// external decision so that it can still be reconciled.
    pub fn fence(&self) {
        let mut s = lock(&self.state);
        let observer = s.observer.clone();
        observer.measure_value(Step::Fence, || {
            let phase = match s.phase {
                Phase::Promoting(op) => Phase::Unconfirmed(op),
                Phase::Unconfirmed(_) | Phase::Promoted(_) => s.phase,
                _ => Phase::Fenced,
            };
            s.transition(phase);
        });
    }

    /// Close new work only for final ownership transfer. Wait outside the
    /// controller for admitted work to finish and prepare the handoff.
    pub fn seal(&self) -> Result<(), Refusal> {
        self.control(Step::Seal, |s| s.transfer(None))
    }

    /// Recheck the gate immediately before the host's ownership decision.
    /// Supply a separately authorized, newer operation with the same profile.
    /// After success no timer or rollback can reopen A during uncertainty.
    pub fn promote(&self, handoff: Operation) -> Result<(), Refusal> {
        self.control(Step::Promote, |s| s.transfer(Some(handoff)))
    }

    /// Reconcile the exact handoff using the host's authoritative outcome.
    /// Supply [`Owner::Source`] only after verified pre-commit cancellation.
    /// A missing commit reply requires [`Owner::Unconfirmed`]. Only a verified
    /// successor acknowledgement can resolve that uncertainty.
    pub fn confirm(&self, handoff: Operation, owner: Owner) -> Result<(), Refusal> {
        self.control(Step::ConfirmRollout, |s| {
            let (expected, unconfirmed) = match s.phase {
                Phase::Promoting(op) => (op, false),
                Phase::Unconfirmed(op) => (op, true),
                _ => return Err(Refusal::Phase(s.phase)),
            };
            let same = identity::decide(
                identity::Rule::Exact,
                expected.id,
                expected.profile,
                handoff.id,
                handoff.profile,
            );
            let phase = match confirmation::decide(same, unconfirmed, owner) {
                Decision::WrongOperation => return Err(Refusal::Operation),
                Decision::RefuseSource => return Err(Refusal::Phase(s.phase)),
                Decision::RollBack => Phase::RolledBack,
                Decision::Wait => Phase::Unconfirmed(expected),
                Decision::Promote => Phase::Promoted(expected),
            };
            s.transition(phase);
            Ok(())
        })
    }
}

impl Member {
    /// Opaque selector for this live registration.
    pub fn id(&self) -> ConnectionId {
        self.id
    }

    /// Pin one handler before any effects. Keep the returned guard until
    /// the whole exchange finishes. No mutex is held during the exchange.
    pub fn begin(&mut self) -> Result<Request<'_>, Refusal> {
        let mut s = lock(&self.state);
        let started = s.refresh();
        let handler = s.admit(self.id).inspect_err(|err| s.refused(err))?;
        let client = s.clients.get_mut(&self.id).expect("registered under lock");
        client.busy = true;
        client.current = handler;
        s.in_flight += 1;
        let wave = s.wave;
        drop(s);
        #[cfg(feature = "telemetry")]
        if let Some(metrics) = &self.metrics {
            metrics.started(handler);
        }
        Ok(Request {
            member: self,
            handler,
            started,
            wave,
            finished: false,
        })
    }
}

impl Drop for Member {
    fn drop(&mut self) {
        let mut s = lock(&self.state);
        // A cancelled request already removed the member and counted it.
        let Some(client) = s.clients.remove(&self.id) else {
            return;
        };
        if client.busy {
            // A forgotten guard cannot prove quiescence for promotion.
            s.transition(Phase::Fenced);
        }
        drop(s);
        #[cfg(feature = "telemetry")]
        if let Some(metrics) = &self.metrics {
            use crate::telemetry::Removal;
            metrics.removed(if client.busy {
                Removal::Forgotten
            } else {
                Removal::Left
            });
        }
    }
}

impl Request<'_> {
    /// The only build the host should invoke for this request.
    pub fn handler(&self) -> Handler {
        self.handler
    }

    /// Record exactly one result, including time spent in the host's I/O.
    pub fn finish(mut self, outcome: Outcome) {
        self.finished = true;
        self.record(outcome);
    }

    fn record(&self, outcome: Outcome) {
        let mut s = lock(&self.member.state);
        let now = s.refresh();
        let elapsed = now.duration_since(self.started);
        s.in_flight -= 1;
        if self.finished {
            s.clients
                .get_mut(&self.member.id)
                .expect("request borrows a live member")
                .busy = false;
        } else {
            s.clients.remove(&self.member.id);
        }
        match self.handler {
            Handler::Source => s.source.record(outcome, elapsed),
            Handler::Candidate => {
                s.candidate.record(outcome, elapsed);
                if self.wave == s.wave
                    && matches!(s.phase, Phase::Rolling | Phase::Paused | Phase::Sealed)
                {
                    s.observations.current.record(outcome, elapsed);
                    s.check_limits();
                }
            }
        }
        // Update pre-registered counters outside the routing lock. Reuse the
        // exact handler and interval recorded above, even after rollback.
        drop(s);
        #[cfg(feature = "telemetry")]
        if let Some(metrics) = &self.member.metrics {
            metrics.request(self.handler, outcome, self.finished, elapsed);
        }
    }
}

impl Drop for Request<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.record(Outcome::Failed);
        }
    }
}
