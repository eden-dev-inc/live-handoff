//! Checkpoints for bytes already outside the kernel and half-closed TCP legs.

use std::fmt;
use std::io::{self, Write};
use std::net::TcpStream;

/// Maximum saved bytes in each unread or unsent buffer, per TCP leg.
pub const MAX_BUFFER: usize = 16 * 1024;

/// Half-close transitions already observed at a protocol safe point.
///
/// The shared kernel socket keeps its shutdown state. These flags let the new
/// application resume its state machine without repeating shutdown or delivery.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Halves {
    /// The application received end of stream on this leg.
    pub read_eof: bool,
    /// The application already shut down the write half of this leg.
    pub write_closed: bool,
}

/// Exact progress at a point where no other task may touch the socket.
#[derive(Default)]
pub struct Progress {
    unread: Vec<u8>,
    pending: Vec<u8>,
    sent: u64,
    halves: Halves,
}

impl fmt::Debug for Progress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Progress")
            .field("unread_bytes", &self.unread.len())
            .field("pending_bytes", &self.pending.len())
            .field("sent", &self.sent)
            .field("halves", &self.halves)
            .finish()
    }
}

impl Progress {
    /// Save bytes read but not consumed and the original current write buffer.
    ///
    /// Supply the sum of successful write counts for this buffer, including
    /// partial writes. Use `None` if cancellation left the count uncertain.
    /// A transport write count says nothing about a peer's application effects.
    ///
    /// # Errors
    ///
    /// Rejects ambiguous or inconsistent offsets, oversized retained buffers and
    /// a pending write on an already closed half.
    pub fn record(
        unread: &[u8],
        outbound: &[u8],
        sent: Option<usize>,
        halves: Halves,
    ) -> io::Result<Self> {
        let sent = sent.ok_or_else(|| invalid("unknown write progress"))?;
        let pending = outbound
            .get(sent..)
            .ok_or_else(|| invalid("write offset exceeds buffer"))?;
        Self::from_parts(unread, pending, sent as u64, halves)
    }

    pub(crate) fn from_parts(
        unread: &[u8],
        pending: &[u8],
        sent: u64,
        halves: Halves,
    ) -> io::Result<Self> {
        if unread.len() > MAX_BUFFER || pending.len() > MAX_BUFFER {
            return Err(invalid("TCP checkpoint exceeds the per-buffer bound"));
        }
        if halves.write_closed && !pending.is_empty() {
            return Err(invalid("pending bytes on a closed write half"));
        }
        if sent.checked_add(pending.len() as u64).is_none() {
            return Err(invalid("write progress overflow"));
        }
        Ok(Self {
            unread: unread.to_vec(),
            pending: pending.to_vec(),
            sent,
            halves,
        })
    }

    /// Bytes to consume before another kernel read on this leg.
    pub fn unread(&self) -> &[u8] {
        &self.unread
    }

    /// Move the unread bytes back into the application's parser.
    pub fn take_unread(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.unread)
    }

    /// Tail to write before any newer output on this leg.
    pub fn pending(&self) -> &[u8] {
        &self.pending
    }

    /// Bytes already accepted from this write buffer by the kernel.
    pub fn sent(&self) -> u64 {
        self.sent
    }

    /// Previously observed half-close transitions.
    pub fn halves(&self) -> Halves {
        self.halves
    }
}

/// One application-owned stream and the progress to restore on this leg.
#[derive(Debug)]
pub struct Endpoint {
    /// Original connected socket. The caller retains responsibility for timeouts.
    pub stream: TcpStream,
    /// Checkpoint for user-space state outside the kernel socket.
    pub progress: Progress,
}

impl From<TcpStream> for Endpoint {
    fn from(stream: TcpStream) -> Self {
        Self {
            stream,
            progress: Progress::default(),
        }
    }
}

impl Endpoint {
    /// Send only the remaining bytes. Honors the stream's existing blocking mode.
    ///
    /// # Errors
    ///
    /// On an I/O error, including `WouldBlock`, the checkpoint still identifies
    /// exactly which bytes remain. Retry only this method when writable.
    pub fn flush_pending(&mut self) -> io::Result<()> {
        while !self.progress.pending.is_empty() {
            match self.stream.write(&self.progress.pending) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    self.progress.sent += n as u64;
                    self.progress.pending.drain(..n);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

/// One logical service connection. A proxy owns both legs together.
#[derive(Debug)]
pub enum Flow {
    /// One accepted client socket.
    Server(Endpoint),
    /// Both established sockets of a byte relay.
    Proxy {
        /// Client-facing leg.
        client: Endpoint,
        /// Existing upstream-facing leg.
        upstream: Endpoint,
    },
}

impl Flow {
    /// Take a server stream, optionally with saved progress.
    pub fn server(client: impl Into<Endpoint>) -> Self {
        Self::Server(client.into())
    }

    /// Take a complete proxy pair. Neither socket is opened by the library.
    pub fn proxy(client: impl Into<Endpoint>, upstream: impl Into<Endpoint>) -> Self {
        Self::Proxy {
            client: client.into(),
            upstream: upstream.into(),
        }
    }

    pub(crate) fn endpoints(&self) -> impl Iterator<Item = &Endpoint> {
        let (first, second) = match self {
            Self::Server(client) => (client, None),
            Self::Proxy { client, upstream } => (client, Some(upstream)),
        };
        std::iter::once(first).chain(second)
    }
}

pub(crate) fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}
