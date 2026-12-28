//! Stage a single authenticated file in a directory controlled by this service.

use super::{Error, Result};
use aws_lc_rs::{digest, signature};
use rustix::fs::OFlags;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Release metadata signed by the application's build authority.
///
/// The version is an increasing release number within a service. A separate
/// host authorization binds this reusable release to one deployment attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Release {
    /// Service identity in the signer's namespace.
    pub service: u64,
    /// Compatibility profile required by both application builds.
    pub profile: u64,
    /// Monotonic release number, independent of the library version.
    pub version: u64,
    /// Exact length of the executable in bytes.
    pub bytes: u64,
    /// SHA-256 of the complete executable.
    pub sha256: [u8; 32],
}

impl Release {
    /// Describe an executable at build time. Sign [`Self::signing_bytes`]
    /// offline with Ed25519. The private key stays outside the service.
    pub fn describe(service: u64, profile: u64, version: u64, binary: &[u8]) -> Self {
        let mut sha256 = [0; 32];
        sha256.copy_from_slice(digest::digest(&digest::SHA256, binary).as_ref());
        Self {
            service,
            profile,
            version,
            bytes: binary.len() as u64,
            sha256,
        }
    }

    /// Canonical message. The versioned domain precedes four unsigned
    /// big-endian 64-bit fields in declaration order and the raw digest.
    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut message = b"live-handoff/release/v1\0".to_vec();
        for n in [self.service, self.profile, self.version, self.bytes] {
            message.extend_from_slice(&n.to_be_bytes());
        }
        message.extend_from_slice(&self.sha256);
        message
    }

    pub(super) fn verify(&self, key: &[u8; 32], sig: &[u8; 64]) -> Result<()> {
        signature::UnparsedPublicKey::new(&signature::ED25519, key)
            .verify(&self.signing_bytes(), sig)
            .map_err(|_| Error::Signature)
    }

    // Require a bounded, framed reader. Read at most one extra byte and
    // never write it to disk. No allocation depends on the uploaded length.
    fn copy(&self, mut input: impl Read, mut output: impl Write) -> Result<()> {
        let mut digest = digest::Context::new(&digest::SHA256);
        let mut buffer = [0; 16 * 1024];
        let mut left = self.bytes;
        while left > 0 {
            let take = left.min(buffer.len() as u64) as usize;
            let n = input.read(&mut buffer[..take])?;
            if n == 0 {
                return Err(Error::Content);
            }
            digest.update(&buffer[..n]);
            output.write_all(&buffer[..n])?;
            left -= n as u64;
        }
        if input.read(&mut buffer[..1])? != 0 || digest.finish().as_ref() != self.sha256 {
            return Err(Error::Content);
        }
        Ok(())
    }
}

pub(super) struct Store {
    directory: PathBuf,
    _lock: File,
}

impl Store {
    pub(super) fn open(directory: &Path) -> Result<Self> {
        let directory = directory.canonicalize()?;
        let lock = File::open(&directory)?;
        let meta = lock.metadata()?;
        if !meta.is_dir()
            || meta.uid() != rustix::process::geteuid().as_raw()
            || meta.mode() & 0o077 != 0
        {
            return Err(Error::Directory);
        }
        lock.try_lock().map_err(io::Error::from)?;
        Ok(Self {
            directory,
            _lock: lock,
        })
    }

    pub(super) fn stage(&self, release: Release, input: impl Read) -> Result<Artifact> {
        // A stale file from a previous process requires host reconciliation.
        // Neither the client nor its manifest can select a local path.
        let path = self.directory.join("candidate");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let meta = file.metadata()?;
        let artifact = Artifact {
            path,
            device: meta.dev(),
            inode: meta.ino(),
        };
        release.copy(input, &mut file)?;
        file.set_permissions(Permissions::from_mode(0o500))?;
        Ok(artifact)
    }
}

pub(super) struct Artifact {
    path: PathBuf,
    device: u64,
    inode: u64,
}

impl Artifact {
    fn owns(&self, meta: &fs::Metadata) -> bool {
        meta.is_file() && meta.dev() == self.device && meta.ino() == self.inode
    }

    pub(super) fn command(&self, release: &Release) -> Result<(Command, File)> {
        // Recheck the on-disk bytes just before launch. The service must
        // exclusively control this directory and all its path components.
        let file = OpenOptions::new()
            .read(true)
            .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
            .open(&self.path)?;
        let meta = file.metadata()?;
        if !self.owns(&meta) || meta.nlink() != 1 || meta.mode() & 0o7777 != 0o500 {
            return Err(Error::Content);
        }
        release.copy(&file, io::sink())?;
        // Pin the opened file across authorization and spawn so a later
        // directory entry cannot redirect execution to a different image.
        let mut command = Command::new(format!("/proc/self/fd/{}", file.as_raw_fd()));
        command.env_clear().arg("--live-handoff");
        Ok((command, file))
    }
}

impl Drop for Artifact {
    fn drop(&mut self) {
        if self
            .path
            .symlink_metadata()
            .is_ok_and(|meta| self.owns(&meta))
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}
