//! Replace a worker, accept another client during the pause and roll back
//! through a fresh deployment. Run with cargo run --example rolling --features supervisor.

#[path = "common/rolling_driver.rs"]
mod driver;
#[cfg(feature = "telemetry")]
#[path = "common/host.rs"]
pub mod host;
#[path = "common/rolling_worker.rs"]
mod worker;

use live_handoff::supervisor::{Acceptor, Supervisor};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

const PROFILE: u64 = 1;
const BUDGET: Duration = Duration::from_secs(30);

fn build(path: &Path) -> Command {
    let mut command = Command::new(path);
    command.arg("--worker");
    command
}

fn connect(acceptor: &mut Acceptor, address: std::net::SocketAddr) -> io::Result<TcpStream> {
    let client = TcpStream::connect(address)?;
    client.set_read_timeout(Some(BUDGET))?;
    client.set_write_timeout(Some(BUDGET))?;
    acceptor.accept()?;
    Ok(client)
}

fn exchange(client: &mut TcpStream, request: u64, expected: u64) -> io::Result<()> {
    client.write_all(&request.to_be_bytes())?;
    let mut response = [0; 17];
    client.read_exact(&mut response)?;
    assert_eq!(response[..8], request.to_be_bytes());
    assert_eq!(response[8..16], expected.to_be_bytes());
    println!(
        "Request {request} answered by generation {expected} on build {}",
        response[16] as char
    );
    Ok(())
}

fn main() -> io::Result<()> {
    let current = std::env::current_exe()?;
    let mut args = std::env::args_os().skip(1);
    match args.next().as_deref().and_then(|s| s.to_str()) {
        Some("--worker") => return worker::serve(),
        Some("--drive") => {
            let next = args
                .next()
                .ok_or_else(|| io::Error::other("missing worker path"))?;
            return driver::run(&current, Path::new(&next));
        }
        None => (),
        _ => return Err(io::Error::other("run without arguments for the demo")),
    }

    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let (mut pool, mut acceptor) = Supervisor::new(listener, PROFILE)?;
    let first = pool.start(1, build(&current), BUDGET)?;
    pool.start(2, build(&current), BUDGET)?;
    // In a service keep the acceptor on a separate thread, as in the driver.
    let mut moved = connect(&mut acceptor, address)?;
    let mut neighbor = connect(&mut acceptor, address)?;
    let attempt = pool.prepare(first, 3, build(&current), BUDGET)?;
    exchange(&mut moved, 1, 1)?;
    assert_eq!(pool.park(attempt)?, 1);
    exchange(&mut neighbor, 2, 2)?;
    let mut newcomer = connect(&mut acceptor, address)?;
    exchange(&mut newcomer, 3, 2)?;
    pool.release(attempt)?;
    pool.recover(attempt, BUDGET)?;
    exchange(&mut moved, 4, 3)?;
    let back = pool.prepare(first, 4, build(&current), BUDGET)?;
    pool.apply(back)?;
    exchange(&mut moved, 5, 4)?;
    exchange(&mut neighbor, 6, 2)?;
    exchange(&mut newcomer, 7, 2)
}
