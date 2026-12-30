//! Worker side of the rolling TCP protocol.

use super::{PARK, RESUMED, RETIRE, SERVING, WARM};
use crate::flow::invalid;
use crate::wire::{self, Channel, deadline};
use crate::{Endpoint, Operation};
use rustix::buffer::spare_capacity;
use rustix::event::epoll::{self, EventData, EventFlags};
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::time::{Duration, Instant};

/// What changed at an application safe point.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Update {
    /// One new connection was appended.
    Accepted,
    /// A cancelled replacement returned all the original connections.
    Resumed,
    /// All connections have been released. Exit the worker successfully now.
    Retire,
}

/// One worker process. Own the control channel and the entire connection set
/// on the same reactor. Poll the worker's descriptor for readability alongside
/// the client sockets. Never read or write the control descriptor yourself.
///
/// Initialize the application before [joining](Self::join). At each safe point
/// make the [clients](Self::clients) vector authoritative, including any unread
/// data and unsent tails in [`crate::Progress`]. No application heap, TLS state,
/// threads or external effects are transferred.
pub struct Worker {
    channel: Channel,
    generation: Operation,
    clients: Vec<Endpoint>,
    retired: bool,
}

impl AsFd for Worker {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.channel.descriptor()
    }
}

impl Worker {
    /// Announce readiness and wait for the supervisor to grant service.
    ///
    /// Standard input must be the exclusive inherited control channel. Use
    /// a budget covering the whole warm standby interval. The descriptors
    /// remain dormant until an explicit grant after the old owner exits.
    /// Exit the process on any error.
    pub fn join(profile: u64, budget: Duration) -> io::Result<Self> {
        let end = deadline(budget)?;
        let channel = Channel::inherited()?;
        let generation = channel.offer(profile, WARM, end)?;
        channel.send(generation, wire::READY, end)?;
        let mut clients = Vec::new();
        while channel.kind(end)? == wire::STAGE {
            clients.push(channel.receive_endpoint(generation, end)?);
        }
        channel.expect(generation, wire::PREPARED, end)?;
        channel.send(generation, wire::PREPARED, end)?;
        channel.expect(generation, wire::COMMIT, end)?;
        channel.send(generation, SERVING, end)?;
        Ok(Self {
            channel,
            generation,
            clients,
            retired: false,
        })
    }

    /// The operation that installed this worker, including the service profile.
    pub fn generation(&self) -> Operation {
        self.generation
    }

    /// Active server sockets in transfer order. Remove closed sockets promptly.
    /// Keep each connection here exactly once, with no other owner or duplicate.
    pub fn clients(&mut self) -> &mut Vec<Endpoint> {
        &mut self.clients
    }

    /// Run one nonblocking Linux event loop on this thread until retirement.
    /// Call this immediately after joining, or integrate [`Self::control`]
    /// into your own reactor. The budget applies to each control exchange.
    ///
    /// The callback handles one ready endpoint and must return promptly at a
    /// safe boundary. Return `Ok(true)` to keep it or `Ok(false)` to close it.
    /// Pending output selects writable readiness. Otherwise the loop waits for
    /// input. Handle client failures locally. `WouldBlock` and `Interrupted`
    /// preserve the endpoint. A disconnected client's socket error closes
    /// only that endpoint. Other errors fail the whole worker.
    ///
    /// The callback must preserve the socket identity and store partial input
    /// and output in the checkpoint. Use a custom reactor for application work
    /// that can make progress without any socket readiness.
    pub fn serve(
        mut self,
        budget: Duration,
        mut ready: impl FnMut(&mut Endpoint) -> io::Result<bool>,
    ) -> io::Result<()> {
        if self.retired {
            return Err(invalid("retired worker"));
        }
        deadline(budget)?;
        let poll = epoll::create(epoll::CreateFlags::CLOEXEC)?;
        epoll::add(&poll, &self, EventData::new_u64(0), EventFlags::IN)?;
        let register = |index: usize, client: &Endpoint| -> io::Result<()> {
            client.stream.set_nonblocking(true)?;
            epoll::add(&poll, &client.stream, token(index), interest(client))?;
            Ok(())
        };
        for (i, client) in self.clients.iter().enumerate() {
            register(i, client)?;
        }
        let mut events = Vec::with_capacity(256);
        loop {
            match epoll::wait(&poll, spare_capacity(&mut events), None) {
                Ok(_) => (),
                Err(rustix::io::Errno::INTR) => continue,
                Err(e) => return Err(e.into()),
            }
            // Process larger indices first. Removing a closed client may
            // move the last element into its place. That element cannot
            // still be waiting for a callback in this batch. Control is last.
            events.sort_unstable_by_key(|event| std::cmp::Reverse(event.data.u64()));
            for event in events.drain(..) {
                let Some(i) = (event.data.u64() as usize).checked_sub(1) else {
                    match self.control(budget)? {
                        Update::Accepted => {
                            let i = self.clients.len() - 1;
                            register(i, &self.clients[i])?;
                        }
                        Update::Resumed => (),
                        Update::Retire => return Ok(()),
                    }
                    continue;
                };
                let client = &mut self.clients[i];
                let before = interest(client);
                let keep = match ready(client) {
                    Ok(keep) => keep,
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) =>
                    {
                        true
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::ConnectionReset
                                | io::ErrorKind::ConnectionAborted
                                | io::ErrorKind::BrokenPipe
                                | io::ErrorKind::NotConnected
                        ) && client
                            .stream
                            .peer_addr()
                            .is_err_and(|err| err.kind() == io::ErrorKind::NotConnected) =>
                    {
                        false
                    }
                    Err(e) => return Err(e),
                };
                if !keep {
                    epoll::delete(&poll, &client.stream)?;
                    self.clients.swap_remove(i);
                }
                if let Some(client) = self.clients.get(i)
                    && (!keep || interest(client) != before)
                {
                    epoll::modify(&poll, &client.stream, token(i), interest(client))?;
                }
            }
        }
    }

    /// Handle one readable control event at an application boundary.
    ///
    /// Finish or checkpoint pending work first, then stop all other I/O until
    /// this call returns. A park waits for either an explicit resume or final
    /// release. On error or [`Update::Retire`] exit without touching any sockets.
    pub fn control(&mut self, budget: Duration) -> io::Result<Update> {
        if self.retired {
            return Err(invalid("retired worker"));
        }
        let result = deadline(budget).and_then(|end| self.handle(end));
        if !matches!(result, Ok(Update::Accepted | Update::Resumed)) {
            self.clients.clear();
            self.retired = true;
        }
        result
    }

    fn handle(&mut self, end: Instant) -> io::Result<Update> {
        if self.channel.kind(end)? == wire::STAGE {
            self.clients
                .push(self.channel.receive_endpoint(self.generation, end)?);
            return Ok(Update::Accepted);
        }
        let next = self.channel.offer(self.generation.profile, PARK, end)?;
        if next.id <= self.generation.id {
            return Err(invalid("stale replacement"));
        }
        for client in &self.clients {
            self.channel.endpoint(next, client, Some(end))?;
        }
        self.channel.send(next, wire::PREPARED, end)?;
        if self.channel.kind(end)? == wire::ABORT {
            self.channel.expect(next, wire::ABORT, end)?;
            self.channel.send(next, RESUMED, end)?;
            Ok(Update::Resumed)
        } else {
            self.channel.expect(next, RETIRE, end)?;
            Ok(Update::Retire)
        }
    }
}

fn token(index: usize) -> EventData {
    EventData::new_u64(index as u64 + 1)
}

fn interest(client: &Endpoint) -> EventFlags {
    if client.progress.pending().is_empty() {
        EventFlags::IN
    } else {
        EventFlags::OUT
    }
}
