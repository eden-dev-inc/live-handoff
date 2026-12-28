//! Synthetic requests. Check the replying process and the consumer's pinned version.

use std::io::{self, Read, Write};

pub fn read<const N: usize>(stream: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    stream.read_exact(&mut bytes)?;
    Ok(bytes)
}

pub fn answer(stream: &mut (impl Read + Write), prefix: Option<u8>) -> io::Result<()> {
    let sequence = match prefix {
        Some(byte) => byte,
        None => read::<1>(stream)?[0],
    };
    assert_eq!(read::<1>(stream)?, [!sequence]);
    stream.write_all(&[sequence])?;
    stream.write_all(&std::process::id().to_be_bytes())?;
    stream.write_all(env!("CARGO_PKG_VERSION").as_bytes())?;
    stream.flush()
}
