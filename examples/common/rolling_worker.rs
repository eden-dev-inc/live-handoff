//! A synthetic fixed-size exchange. The first eight bytes identify the
//! request. Each reply carries the serving generation and compiled build.
use crate::{BUDGET, PROFILE};
use live_handoff::supervisor::Worker;
use live_handoff::{Endpoint, Halves, Progress};
use std::io::{self, Read};
use std::os::unix::net::UnixStream;

const BUILD: u8 = match option_env!("ROLLING_BUILD") {
    Some(tag) => tag.as_bytes()[0],
    None => env!("CARGO_PKG_VERSION").as_bytes()[0],
};

fn serve_one(client: &mut Endpoint, generation: u64) -> io::Result<bool> {
    if client.progress.pending().is_empty() {
        let mut frame = [0_u8; 17];
        let prefix = client.progress.unread();
        if prefix.len() >= 8 {
            return Err(io::Error::other("invalid partial exchange"));
        }
        frame[..prefix.len()].copy_from_slice(prefix);
        let count = client.stream.read(&mut frame[prefix.len()..8])?;
        if count == 0 {
            return Ok(false);
        }
        let n = prefix.len() + count;
        if n < 8 {
            client.progress = Progress::record(&frame[..n], &[], Some(0), Halves::default())?;
            return Ok(true);
        }
        frame[8..16].copy_from_slice(&generation.to_be_bytes());
        frame[16] = BUILD;
        client.progress = Progress::record(&[], &frame, Some(0), Halves::default())?;
    }
    client.flush_pending()?;
    Ok(true)
}

pub(super) fn serve() -> io::Result<()> {
    // The interruption test holds initialization behind a local barrier.
    if let Some(barrier) = std::env::var_os("ROLLING_SLOW_INIT") {
        let mut wait = UnixStream::connect(barrier)?;
        wait.set_read_timeout(Some(BUDGET))?;
        wait.read_exact(&mut [0])?;
    }
    let worker = Worker::join(PROFILE, BUDGET * 2)?;
    let generation = worker.generation().id;
    worker.serve(BUDGET * 2, |client| match serve_one(client, generation) {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::ConnectionReset | io::ErrorKind::BrokenPipe
            ) =>
        {
            Ok(false)
        }
        result => result,
    })
}
