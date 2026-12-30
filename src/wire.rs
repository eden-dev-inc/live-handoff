//! Versioned, bounded messages on a private inherited Linux sequenced socket.
//! Each packet carries its entire payload and any descriptors in one send.

use crate::flow::{Endpoint, Flow, Halves, MAX_BUFFER, Progress, invalid};
use crate::upgrade::{Operation, Shape};
use rustix::io::{FdFlags, fcntl_getfd, fcntl_setfd};
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags, SocketFlags, SocketType, ipproto,
    recvmsg, sendmsg, socketpair, sockopt,
};
use std::io::{self, IoSlice, IoSliceMut, Read};
use std::mem::MaybeUninit;
use std::net::{TcpListener, TcpStream};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::time::{Duration, Instant};

const VERSION: &[u8; 4] = b"NH\0\x01";
const MAX_PACKET: usize = 128 + MAX_BUFFER * 4;
const MAX_FDS: usize = 3;

pub(crate) const OFFER: u8 = 1;
pub(crate) const READY: u8 = 2;
pub(crate) const STAGE: u8 = 3;
pub(crate) const PREPARED: u8 = 4;
pub(crate) const COMMIT: u8 = 5;
pub(crate) const ACTIVE: u8 = 6;
pub(crate) const ABORT: u8 = 7;
// A distinct offer prevents a TCP-only peer from acknowledging half a bundle.
#[cfg(feature = "shardmap")]
pub(crate) const CACHE_OFFER: u8 = 8;

pub(crate) fn deadline(budget: Duration) -> io::Result<Instant> {
    if budget.is_zero() {
        return Err(invalid("a positive timeout is required"));
    }
    Instant::now()
        .checked_add(budget)
        .ok_or_else(|| invalid("timeout overflow"))
}

pub(crate) fn remaining(end: Instant) -> io::Result<Duration> {
    let duration = end.saturating_duration_since(Instant::now());
    if duration.is_zero() {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(duration)
}

fn transport(error: rustix::io::Errno) -> io::Error {
    let e = io::Error::from(error);
    if e.kind() == io::ErrorKind::WouldBlock {
        return io::ErrorKind::TimedOut.into();
    }
    e
}

fn check_tcp(fd: impl AsFd, listener: bool) -> io::Result<()> {
    if sockopt::socket_domain(&fd)? != AddressFamily::INET
        || sockopt::socket_type(&fd)? != SocketType::STREAM
        || sockopt::socket_protocol(&fd)? != Some(ipproto::TCP)
        || sockopt::socket_acceptconn(&fd)? != listener
    {
        return Err(invalid("expected IPv4 TCP descriptor of the declared kind"));
    }
    Ok(())
}

// A one-shot handoff can offer an arbitrary stream. The pool only relays
// sockets already accepted by its own listener. A peer may reset between
// sendmsg and recvmsg, or while a checkpoint is frozen. Pass that endpoint
// through for local disconnect handling without failing unrelated clients.
#[derive(Clone, Copy)]
enum Origin {
    Offered,
    #[cfg(feature = "supervisor")]
    Accepted,
}

impl Origin {
    fn check(self, stream: &TcpStream) -> io::Result<()> {
        match stream.peer_addr() {
            Ok(_) => Ok(()),
            #[cfg(feature = "supervisor")]
            Err(e) if matches!(self, Self::Accepted) && e.kind() == io::ErrorKind::NotConnected => {
                Ok(())
            }
            Err(e) => Err(e),
        }
    }
}

pub(crate) struct Channel(OwnedFd);

impl Channel {
    pub(crate) fn pair() -> io::Result<(Self, OwnedFd)> {
        let (a, b) = socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )?;
        Ok((Self(a), b))
    }

    pub(crate) fn inherited() -> io::Result<Self> {
        let fd = io::stdin().as_fd().try_clone_to_owned()?;
        if sockopt::socket_domain(&fd)? != AddressFamily::UNIX
            || sockopt::socket_type(&fd)? != SocketType::SEQPACKET
        {
            return Err(invalid(
                "expected the inherited private upgrade channel on stdin",
            ));
        }
        // The launch channel is reserved for this generation. Subprocesses
        // started later by the application must not inherit it through fd 0.
        let stdin = io::stdin();
        fcntl_setfd(&stdin, fcntl_getfd(&stdin)? | FdFlags::CLOEXEC)?;
        Ok(Self(fd))
    }

    pub(crate) fn send(&self, op: Operation, kind: u8, end: Instant) -> io::Result<()> {
        self.packet(op, kind, &[], &[], Some(end))
    }

    fn packet(
        &self,
        op: Operation,
        kind: u8,
        bytes: &[u8],
        fds: &[BorrowedFd<'_>],
        end: Option<Instant>,
    ) -> io::Result<()> {
        let mut header = Vec::from(VERSION.as_slice());
        header.push(kind);
        header.extend(op.id.to_be_bytes());
        header.extend(op.profile.to_be_bytes());
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        if !fds.is_empty() && !control.push(SendAncillaryMessage::ScmRights(fds)) {
            return Err(invalid("too many descriptors"));
        }
        let mut flags = SendFlags::NOSIGNAL;
        if let Some(end) = end {
            sockopt::set_socket_timeout(&self.0, sockopt::Timeout::Send, Some(remaining(end)?))?;
        } else {
            flags |= SendFlags::DONTWAIT;
        }
        let count = sendmsg(
            &self.0,
            &[IoSlice::new(&header), IoSlice::new(bytes)],
            &mut control,
            flags,
        )
        .map_err(|e| {
            if end.is_some() {
                transport(e)
            } else {
                e.into()
            }
        })?;
        if count != header.len() + bytes.len() {
            return Err(invalid("incomplete local packet"));
        }
        Ok(())
    }

    // A stopped process can resume with EINTR on Linux sockets with a
    // receive timeout. Retry just the uncompleted read, always charging
    // elapsed time against the same deadline. Never resend a grant.
    fn receive_until<T>(
        &self,
        end: Instant,
        mut receive: impl FnMut() -> rustix::io::Result<T>,
    ) -> io::Result<T> {
        loop {
            sockopt::set_socket_timeout(&self.0, sockopt::Timeout::Recv, Some(remaining(end)?))?;
            match receive() {
                Err(rustix::io::Errno::INTR) => continue,
                result => return result.map_err(transport),
            }
        }
    }

    fn read(&self, kind: u8, expected: Option<Operation>, end: Instant) -> io::Result<Packet> {
        let mut data = vec![0; if kind == STAGE { MAX_PACKET } else { 21 }];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS))];
        let mut control = RecvAncillaryBuffer::new(&mut space);
        // ACTIVE is the final packet on this one-shot channel. Keep it in the
        // kernel until the coordinator records its decision. A failed readback
        // can then retrieve the same receipt without issuing another commit.
        let mut flags = RecvFlags::CMSG_CLOEXEC;
        if kind == ACTIVE {
            flags |= RecvFlags::PEEK;
        }
        let msg = self.receive_until(end, || {
            recvmsg(
                &self.0,
                &mut [IoSliceMut::new(&mut data)],
                &mut control,
                flags,
            )
        })?;
        if msg.bytes == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if msg
            .flags
            .intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
        {
            return Err(invalid("truncated upgrade message"));
        }
        let mut fds = Vec::new();
        for item in control.drain() {
            let RecvAncillaryMessage::ScmRights(rights) = item else {
                return Err(invalid("unknown ancillary message"));
            };
            fds.extend(rights);
        }
        data.truncate(msg.bytes);
        let mut src = data.as_slice();
        if &take::<4>(&mut src)? != VERSION {
            return Err(invalid("unsupported wire version"));
        }
        let [tag] = take(&mut src)?;
        let op = Operation {
            id: u64::from_be_bytes(take(&mut src)?),
            profile: u64::from_be_bytes(take(&mut src)?),
        };
        op.validate()?;
        // A matching pre-commit cancellation is a normal worker exit. A
        // different operation, extra data or a late abort remains an error.
        if tag == ABORT
            && matches!(kind, STAGE | COMMIT)
            && expected == Some(op)
            && fds.is_empty()
            && src.is_empty()
        {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        if tag != kind || expected.is_some_and(|o| o != op) {
            return Err(invalid("unexpected operation or phase"));
        }
        if kind != STAGE && (!fds.is_empty() || !src.is_empty()) {
            return Err(invalid("unexpected control payload"));
        }
        Ok(Packet {
            op,
            bytes: src.to_vec(),
            fds,
        })
    }

    #[cfg(feature = "shardmap")]
    pub(crate) fn launcher(&self) -> io::Result<crate::cache::Peer> {
        let cred = sockopt::socket_peercred(&self.0)?;
        Ok(crate::cache::Peer {
            pid: cred.pid.as_raw_pid() as u32,
            uid: cred.uid.as_raw(),
        })
    }

    pub(crate) fn offer(&self, profile: u64, kind: u8, end: Instant) -> io::Result<Operation> {
        let op = self.read(kind, None, end)?.op;
        if op.profile != profile {
            return Err(invalid("application profile mismatch"));
        }
        Ok(op)
    }

    pub(crate) fn expect(&self, op: Operation, kind: u8, end: Instant) -> io::Result<()> {
        self.read(kind, Some(op), end).map(|_| ())
    }

    pub(crate) fn stage(
        &self,
        op: Operation,
        listener: Option<&TcpListener>,
        flow: Option<&Flow>,
        end: Instant,
    ) -> io::Result<()> {
        self.endpoints(
            op,
            listener,
            flow.into_iter().flat_map(Flow::endpoints),
            Origin::Offered,
            Some(end),
        )
    }

    #[cfg(feature = "supervisor")]
    pub(crate) fn endpoint(
        &self,
        op: Operation,
        client: &Endpoint,
        end: Option<Instant>,
    ) -> io::Result<()> {
        self.endpoints(op, None, std::iter::once(client), Origin::Accepted, end)
    }

    #[cfg(feature = "supervisor")]
    pub(crate) fn receive_endpoint(&self, op: Operation, end: Instant) -> io::Result<Endpoint> {
        let packet = self.read(STAGE, Some(op), end)?;
        match packet.decode(Shape::Server, Origin::Accepted)? {
            (None, Some(Flow::Server(client))) => Ok(client),
            _ => Err(invalid("expected one server socket")),
        }
    }

    #[cfg(feature = "supervisor")]
    pub(crate) fn descriptor(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }

    // Look ahead without consuming ancillary descriptors. The selected read
    // still validates the entire packet, operation and descriptor count.
    #[cfg(feature = "supervisor")]
    pub(crate) fn kind(&self, end: Instant) -> io::Result<u8> {
        let mut header = [0_u8; 5];
        let (count, _) = self.receive_until(end, || {
            rustix::net::recv(&self.0, &mut header[..], RecvFlags::PEEK)
        })?;
        if count != header.len() || &header[..4] != VERSION {
            return Err(invalid("missing or invalid control header"));
        }
        Ok(header[4])
    }

    fn endpoints<'a>(
        &self,
        op: Operation,
        listener: Option<&TcpListener>,
        legs: impl Iterator<Item = &'a Endpoint>,
        origin: Origin,
        end: Option<Instant>,
    ) -> io::Result<()> {
        let mut fds = Vec::new();
        let mut data = vec![u8::from(listener.is_some()), 0];
        if let Some(socket) = listener {
            check_tcp(socket, true)?;
            fds.push(socket.as_fd());
        }
        for leg in legs {
            check_tcp(&leg.stream, false)?;
            origin.check(&leg.stream)?;
            fds.push(leg.stream.as_fd());
            data[1] += 1;
            let p = &leg.progress;
            let halves = p.halves();
            data.push(u8::from(halves.read_eof) | (u8::from(halves.write_closed) << 1));
            data.extend(p.sent().to_be_bytes());
            for bytes in [p.unread(), p.pending()] {
                data.extend((bytes.len() as u16).to_be_bytes());
                data.extend(bytes);
            }
        }
        self.packet(op, STAGE, &data, &fds, end)
    }

    pub(crate) fn receive(
        &self,
        op: Operation,
        shape: Shape,
        end: Instant,
    ) -> io::Result<(Option<TcpListener>, Option<Flow>)> {
        self.read(STAGE, Some(op), end)?
            .decode(shape, Origin::Offered)
    }
}

struct Packet {
    op: Operation,
    bytes: Vec<u8>,
    fds: Vec<OwnedFd>,
}

fn take<const N: usize>(src: &mut &[u8]) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    src.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn buffer<'a>(src: &mut &'a [u8]) -> io::Result<&'a [u8]> {
    let count = usize::from(u16::from_be_bytes(take(src)?));
    let (prefix, rest) = src
        .split_at_checked(count)
        .ok_or_else(|| invalid("invalid buffer length"))?;
    *src = rest;
    Ok(prefix)
}

impl Packet {
    fn decode(
        self,
        shape: Shape,
        origin: Origin,
    ) -> io::Result<(Option<TcpListener>, Option<Flow>)> {
        let mut src = self.bytes.as_slice();
        let [listener, legs] = take(&mut src)?;
        if listener > 1
            || legs != shape as u8
            || listener + legs == 0
            || self.fds.len() != usize::from(listener + legs)
        {
            return Err(invalid("incompatible connection set"));
        }
        let mut fds = self.fds.into_iter();
        let mut next = || fds.next().ok_or_else(|| invalid("missing socket"));
        let listener = if listener == 1 {
            let fd = next()?;
            check_tcp(&fd, true)?;
            Some(TcpListener::from(fd))
        } else {
            None
        };
        let mut endpoint = || -> io::Result<Endpoint> {
            let fd = next()?;
            check_tcp(&fd, false)?;
            let stream = TcpStream::from(fd);
            origin.check(&stream)?;
            let [flags] = take(&mut src)?;
            if flags > 3 {
                return Err(invalid("unknown half-close state"));
            }
            let halves = Halves {
                read_eof: flags & 1 != 0,
                write_closed: flags & 2 != 0,
            };
            let sent = u64::from_be_bytes(take(&mut src)?);
            let progress =
                Progress::from_parts(buffer(&mut src)?, buffer(&mut src)?, sent, halves)?;
            Ok(Endpoint { stream, progress })
        };
        let flow = match shape {
            Shape::Listener => None,
            Shape::Server => Some(Flow::server(endpoint()?)),
            Shape::Proxy => {
                let a = endpoint()?;
                let b = endpoint()?;
                if a.stream.local_addr()? == b.stream.local_addr()?
                    && a.stream.peer_addr()? == b.stream.peer_addr()?
                {
                    return Err(invalid("proxy legs refer to the same socket"));
                }
                Some(Flow::proxy(a, b))
            }
        };
        if !src.is_empty() {
            return Err(invalid("trailing checkpoint bytes"));
        }
        Ok((listener, flow))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lost_readback_can_observe_the_same_decision_after_peer_exit() -> io::Result<()> {
        let (source, fd) = Channel::pair()?;
        let target = Channel(fd);
        let op = Operation { id: 4, profile: 9 };
        let end = deadline(Duration::from_secs(2))?;
        assert_eq!(
            source
                .expect(op, ACTIVE, deadline(Duration::from_millis(5))?)
                .err()
                .map(|e| e.kind()),
            Some(io::ErrorKind::TimedOut)
        );
        target.send(op, ACTIVE, end)?;
        source.expect(op, ACTIVE, end)?; // Caller lost this readback before recording it.
        drop(target);
        assert!(
            source
                .expect(Operation { id: 5, ..op }, ACTIVE, end)
                .is_err()
        );
        source.expect(op, ACTIVE, end)
    }

    #[test]
    fn only_an_exact_precommit_abort_signals_cancellation() -> io::Result<()> {
        let (source, fd) = Channel::pair()?;
        let target = Channel(fd);
        let op = Operation { id: 41, profile: 5 };
        let end = deadline(Duration::from_secs(2))?;
        for phase in [STAGE, COMMIT] {
            source.send(op, ABORT, end)?;
            assert_eq!(
                target.read(phase, Some(op), end).err().map(|e| e.kind()),
                Some(io::ErrorKind::ConnectionAborted)
            );
        }
        source.send(op, ABORT, end)?;
        assert_eq!(
            target
                .expect(Operation { id: 42, ..op }, COMMIT, end)
                .err()
                .map(|e| e.kind()),
            Some(io::ErrorKind::InvalidData)
        );
        source.send(op, ABORT, end)?;
        assert_eq!(
            target.expect(op, ACTIVE, end).err().map(|e| e.kind()),
            Some(io::ErrorKind::InvalidData)
        );
        Ok(())
    }

    #[test]
    fn a_closed_peer_cannot_authorize_any_operation() -> io::Result<()> {
        let (source, fd) = Channel::pair()?;
        drop(fd);
        let op = Operation { id: 26, profile: 3 };
        let end = deadline(Duration::from_secs(1))?;
        assert!(source.expect(op, ACTIVE, end).is_err());
        assert!(source.send(op, COMMIT, end).is_err());
        Ok(())
    }
}
