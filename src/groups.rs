//! Bound concurrent transfers across independently supervised worker groups.
//!
//! Use one entry per set of sockets sharing a source exit requirement. Give
//! each group a fresh [`Operation`]. Keep a single schedule in the supervisor
//! and send work to workers without waiting for other groups to finish.
//! [`Schedule::start`] reserves capacity. It never spawns or blocks a worker.
//! The host verifies worker reports and owns deadlines, grants and recovery.
//!
//! ```
//! use live_handoff::{Operation, groups::{Event, Schedule}};
//! # fn main() -> Result<(), live_handoff::groups::Error> {
//! let groups = (1..=3).map(|id| Operation { id, profile: 8 });
//! let mut plan = Schedule::new(groups, 2)?;
//! let slow = plan.start().expect("first worker");
//! let ready = plan.start().expect("second worker");
//! assert!(plan.start().is_none());
//! // Before sending any permission for the second group to commit.
//! plan.record(ready, Event::BeginCommit)?;
//! // Only once every successor is verified and ready to serve.
//! plan.record(ready, Event::Activated)?;
//! assert_eq!(plan.start().map(|op| op.id), Some(3));
//! // The first group never received permission and has resumed on A.
//! plan.record(slow, Event::Restored)?;
//! # Ok(()) }
//! ```
//!
//! Scheduling and socket ownership are separate. Never place the same source,
//! descriptor, store or other exclusive resource in two independent groups.
//! On supervisor loss, re-establish custody externally before starting a new
//! schedule. Dropping this value does not cancel, commit or restore anything.

mod capacity;

use crate::Operation;
use crate::observe::{Observer, Step};
use std::fmt;

/// State of an entire group. A mixed or incomplete outcome needs reconciliation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    /// Waiting for a free slot.
    Queued,
    /// The host can prepare or cancel, without allowing any member to commit.
    Preparing,
    /// A member may commit. A late cancellation cannot reopen the group.
    Committing,
    /// Ownership needs reconciliation. Capacity remains reserved.
    Unconfirmed,
    /// Every original owner resumed before commitment.
    Restored,
    /// The successors are the exclusive serving owners.
    Activated,
    /// The host verified shutdown of all participants. Recover cold.
    Stopped,
}

/// A supervisor action or authenticated observation for one exact operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    /// Record *before* allowing any member to issue an irreversible commit.
    /// If a grant already permits commit, record this before sending the grant.
    BeginCommit,
    /// Before any commit permission, all sources resumed and the attempt ended.
    Restored,
    /// A commit may have happened. Keep ambiguous paths closed.
    Unconfirmed,
    /// All required exits, authorizations and activations were verified.
    Activated,
    /// All participants are fenced and stopped. No old handle can resume.
    Stopped,
}

impl Event {
    fn step(self) -> Step {
        match self {
            Self::BeginCommit => Step::GroupCommit,
            Self::Restored => Step::GroupRestored,
            Self::Unconfirmed => Step::GroupUnconfirmed,
            Self::Activated => Step::GroupActivated,
            Self::Stopped => Step::GroupStopped,
        }
    }
}

/// Reason a plan or a supervisor event was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    /// Empty plan, zero limit, invalid operation or non-increasing ID.
    Configuration,
    /// Unknown operation ID or a mismatched profile.
    Operation,
    /// The operation exists but the requested transition is unsafe or stale.
    Phase,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Configuration => "invalid worker group plan",
            Self::Operation => "unknown worker group operation",
            Self::Phase => "invalid worker group transition",
        })
    }
}

impl std::error::Error for Error {}

/// A single-use, in-memory supervisor plan. Groups may finish in any order.
///
/// This counts simultaneous transfers, including uncertain ones, rather than
/// the number of running processes or enrolled sockets. Each call takes only
/// a local mutable borrow. Perform all network and process I/O outside it.
#[derive(Debug)]
pub struct Schedule {
    groups: Vec<(Operation, Phase)>,
    limit: usize,
    issued: usize,
    active: usize,
    pub(crate) observer: Observer,
}

impl Schedule {
    /// Choose the start order and maximum number of unresolved groups.
    ///
    /// Supply at least one operation with nonzero fields, strictly increasing
    /// IDs and a positive limit. Bind these IDs to trusted worker inventories.
    /// Keep IDs unique across attempts, including after supervisor restarts.
    pub fn new(
        operations: impl IntoIterator<Item = Operation>,
        limit: usize,
    ) -> Result<Self, Error> {
        if limit == 0 {
            return Err(Error::Configuration);
        }
        let mut last = 0;
        let mut groups = Vec::new();
        for operation in operations {
            if operation.id <= last || operation.validate().is_err() {
                return Err(Error::Configuration);
            }
            last = operation.id;
            groups.push((operation, Phase::Queued));
        }
        if groups.is_empty() {
            return Err(Error::Configuration);
        }
        Ok(Self {
            groups,
            limit,
            issued: 0,
            active: 0,
            observer: Observer::default(),
        })
    }

    /// Reserve one available slot for the next group, or return `None` if
    /// all slots are occupied or every group already started. Poll again
    /// after a terminal report. An issued operation is never issued again.
    #[must_use]
    pub fn start(&mut self) -> Option<Operation> {
        if !capacity::allows(
            self.issued as u64,
            self.groups.len() as u64,
            self.active as u64,
            self.limit as u64,
        ) {
            return None;
        }
        Some(self.observer.measure_value(Step::GroupStart, || {
            let (operation, phase) = &mut self.groups[self.issued];
            *phase = Phase::Preparing;
            self.issued += 1;
            self.active += 1;
            *operation
        }))
    }

    /// Count outstanding transfers, including unconfirmed ownership.
    pub fn active(&self) -> usize {
        self.active
    }

    /// True when no group remains queued or outstanding. Inspect each
    /// [phase](Self::phase) to distinguish activation, rollback and shutdown.
    pub fn is_finished(&self) -> bool {
        self.issued == self.groups.len() && self.active == 0
    }

    /// Inspect the group for the exact operation, including its profile.
    pub fn phase(&self, operation: Operation) -> Result<Phase, Error> {
        Ok(self.groups[self.index(operation)?].1)
    }

    fn index(&self, operation: Operation) -> Result<usize, Error> {
        self.groups
            .binary_search_by_key(&operation.id, |(op, _)| op.id)
            .ok()
            .filter(|&i| self.groups[i].0 == operation)
            .ok_or(Error::Operation)
    }

    /// Apply an event to only the named group. Refusal leaves the plan intact.
    ///
    /// Record [`Event::BeginCommit`] before allowing the first irreversible
    /// action. After that, only confirmed activation or a verified full stop
    /// can release capacity. Never infer either from elapsed time or a missing
    /// reply. Do not release a partially committed group member by member.
    pub fn record(&mut self, operation: Operation, event: Event) -> Result<Phase, Error> {
        let index = self.index(operation);
        self.observer.measure(event.step(), || {
            let phase = &mut self.groups[index?].1;
            *phase = match (*phase, event) {
                (Phase::Preparing, Event::BeginCommit) => Phase::Committing,
                (Phase::Preparing, Event::Restored) => Phase::Restored,
                (Phase::Committing | Phase::Unconfirmed, Event::Unconfirmed) => Phase::Unconfirmed,
                (Phase::Committing | Phase::Unconfirmed, Event::Activated) => Phase::Activated,
                (Phase::Preparing | Phase::Committing | Phase::Unconfirmed, Event::Stopped) => {
                    Phase::Stopped
                }
                _ => return Err(Error::Phase),
            };
            if matches!(*phase, Phase::Activated | Phase::Restored | Phase::Stopped) {
                self.active -= 1;
            }
            Ok(*phase)
        })
    }
}
