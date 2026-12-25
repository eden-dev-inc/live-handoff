//! Retain both sockets of a proxy after client FIN and a partial upstream send.

mod common;
#[path = "common/host.rs"]
pub mod host;
use common::{Service, bounded, eof, read_exact};
use host::Host;
use live_handoff::{Endpoint, Flow, Halves, Shape};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};

struct Proxy;

impl Service for Proxy {
    const SHAPE: Shape = Shape::Proxy;

    fn start(host: &Host, mut client: TcpStream, upstream_port: u16) -> io::Result<Flow> {
        let mut back = bounded(TcpStream::connect(("127.0.0.1", upstream_port))?)?;
        let mut request = [0; 4];
        client.read_exact(&mut request)?;
        back.write_all(&request)?;
        read_exact(&mut back, b"ok-one\n")?;
        client.write_all(b"ok-one\n")?;
        client.read_exact(&mut request)?;
        eof(&mut client)?;
        let sent = back.write(&request[..2])?;
        let front = host.checkpoint(
            &[],
            &[],
            Some(0),
            Halves {
                read_eof: true,
                write_closed: false,
            },
        )?;
        let pending = host.checkpoint(&[], &request, Some(sent), Halves::default())?;
        Ok(Flow::proxy(
            Endpoint {
                stream: client,
                progress: front,
            },
            Endpoint {
                stream: back,
                progress: pending,
            },
        ))
    }

    fn resume(host: &Host, flow: &mut Flow) -> io::Result<()> {
        let Flow::Proxy { client, upstream } = flow else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        assert!(client.progress.halves().read_eof);
        assert!(upstream.progress.sent() > 0 && !upstream.progress.pending().is_empty());
        host.flush_pending(upstream)?;
        upstream.stream.shutdown(Shutdown::Write)?;
        io::copy(&mut upstream.stream, &mut client.stream)?;
        client.stream.shutdown(Shutdown::Write)
    }
}

fn main() -> io::Result<()> {
    common::run::<Proxy>()
}
