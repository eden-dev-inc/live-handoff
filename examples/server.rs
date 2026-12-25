//! Upgrade a line server between the first and second fragments of a request.

mod common;
#[path = "common/host.rs"]
pub mod host;
use common::{Service, eof, read_exact};
use host::Host;
use live_handoff::{Endpoint, Flow, Halves, Shape};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};

struct Server;

impl Service for Server {
    const SHAPE: Shape = Shape::Server;

    fn start(host: &Host, mut client: TcpStream, _: u16) -> io::Result<Flow> {
        read_exact(&mut client, b"one\n")?;
        client.write_all(b"ok-one\n")?;
        let mut prefix = [0; 2];
        client.read_exact(&mut prefix)?;
        let progress = host.checkpoint(&prefix, &[], Some(0), Halves::default())?;
        Ok(Flow::server(Endpoint {
            stream: client,
            progress,
        }))
    }

    fn resume(host: &Host, flow: &mut Flow) -> io::Result<()> {
        let Flow::Server(endpoint) = flow else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        let mut request = host.take_unread(&mut endpoint.progress);
        let mut rest = [0; 2];
        endpoint.stream.read_exact(&mut rest)?;
        request.extend(rest);
        assert_eq!(request, b"two\n");
        eof(&mut endpoint.stream)?;
        endpoint.stream.write_all(b"ok-two\n")?;
        endpoint.stream.shutdown(Shutdown::Write)
    }
}

fn main() -> io::Result<()> {
    common::run::<Server>()
}
