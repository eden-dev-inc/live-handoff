//! Admission and sealing share one short critical section. No worker
//! response, application callback or blocking send runs under this lock.

use crate::wire::Channel;
use crate::{Endpoint, Operation};
use std::io;
use std::net::TcpListener;
use std::os::fd::{AsFd, BorrowedFd};
use std::sync::{Arc, Mutex};

pub(super) type Routes = Arc<Mutex<Vec<Option<(Operation, Arc<Channel>)>>>>;

/// The stable listener and its round-robin dispatcher. Run this independently
/// of the controller. It has room for one accepted but undispatched client.
///
/// Poll [`AsFd`] for listener readiness if using nonblocking mode. A saturated
/// worker is skipped. If every queue is full, retry [`Self::accept`] after a
/// bounded backoff even without another listener event.
pub struct Acceptor {
    pub(super) listener: TcpListener,
    pub(super) routes: Routes,
    pub(super) next: usize,
    pub(super) pending: Option<Endpoint>,
}

impl AsFd for Acceptor {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.listener.as_fd()
    }
}

impl Acceptor {
    /// Accept and dispatch one client. Returns the chosen worker slot.
    /// Inherits the listener's blocking mode. [`io::ErrorKind::WouldBlock`]
    /// means either no connection is ready or none could be dispatched.
    pub fn accept(&mut self) -> io::Result<usize> {
        let client = match self.pending.take() {
            Some(client) => client,
            None => self.listener.accept()?.0.into(),
        };
        let mut routes = self.routes.lock().expect("admission lock");
        for offset in 0..routes.len() {
            let slot = (self.next + offset) % routes.len();
            let Some((generation, channel)) = &routes[slot] else {
                continue;
            };
            // A successful atomic send must precede any subsequent PARK on
            // this same channel. The receiving worker is now the only owner.
            match channel.endpoint(*generation, &client, None) {
                Ok(()) => {
                    self.next = slot + 1;
                    return Ok(slot);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => routes[slot] = None,
                Err(e) => return Err(e),
            }
        }
        self.pending = Some(client);
        Err(io::ErrorKind::WouldBlock.into())
    }

    /// True if the next call will retry a previously accepted connection.
    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }
}
