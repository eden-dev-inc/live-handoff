//! TLS queue custody for the explicitly buffered profile. The original
//! cursors stay intact until commit. Only lengths reach the application.

use alloc::vec::Vec;

use aws_lc_rs::aead::{Aad, NONCE_LEN, Nonce};
use zeroize::Zeroizing;

use super::{Error, Grant, TransportKey};
use crate::ConnectionCommon;
use crate::common_state::DEFAULT_BUFFER_LIMIT;
use crate::msgs::codec::{Codec, Reader};
use crate::msgs::message::HEADER_SIZE;

#[cfg(all(test, not(feature = "fips")))]
mod test;

/// Per-connection queue sizes in bytes, also used for admission limits.
///
/// The default is zero in every lane and keeps the original idle-only
/// format. To admit buffered transfers, set the same explicit limits on
/// both profiles. These counts exclude kernel queues and application state.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BufferSizes {
    /// Bytes of a single incomplete TLS record, including its header prefix.
    pub partial_record: usize,
    /// Decrypted application bytes the caller has not yet read.
    pub unread_plaintext: usize,
    /// Unsent encrypted bytes, including a deferred KeyUpdate reply.
    pub pending_tls: usize,
}

// RFC 8446 section 5.2. The selected suite also needs a type byte and tag.
const MAX_CIPHERTEXT: usize = (1 << 14) + 256;
const TAG_LEN: usize = 16;
const LENGTHS: usize = 3 * 4;

// An update notification has five handshake bytes, one inner content type
// byte and a tag in our fixed, unpadded AES-128-GCM profile.
const UPDATE_SIZE: usize = HEADER_SIZE + 5 + 1 + TAG_LEN;

#[derive(Clone, Copy, Default)]
pub(crate) struct BufferPolicy {
    pub(super) limits: BufferSizes,
    pub(super) updates: bool,
}

impl BufferPolicy {
    pub(crate) fn new(limits: BufferSizes, updates: bool) -> Result<Self, Error> {
        if updates && limits.pending_tls == 0 {
            return Err(Error::Profile);
        }
        Ok(Self {
            limits: limits.checked()?,
            updates,
        })
    }
}

// Never identify a control record by guessing from ciphertext. Only a
// request queued by this owner or rustls's deferred reply is eligible.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Output {
    Application,
    Request,
    Reply,
    Unsupported,
}

impl Output {
    // A trailing update has already advanced the write generation. No
    // record in the new generation may have been emitted behind it.
    pub(super) fn valid(self, pending: usize, write: u64) -> bool {
        match self {
            Self::Application => pending == 0 || write != 0,
            Self::Request => pending != 0 && write == 0,
            Self::Reply => pending >= UPDATE_SIZE && write == 0,
            Self::Unsupported => false,
        }
    }

    pub(super) fn encode(self, out: &mut Vec<u8>) -> Result<(), Error> {
        out.push(match self {
            Self::Application => 0,
            Self::Request => 1,
            Self::Reply => 2,
            Self::Unsupported => return Err(Error::Busy),
        });
        Ok(())
    }

    pub(super) fn read(reader: &mut Reader<'_>) -> Result<Self, Error> {
        match u8::read(reader) {
            Ok(0) => Ok(Self::Application),
            Ok(1) => Ok(Self::Request),
            Ok(2) => Ok(Self::Reply),
            _ => Err(Error::Invalid),
        }
    }
}

pub(crate) fn request_update<D>(conn: &mut ConnectionCommon<D>) -> Result<(), Error> {
    if !super::established(conn)
        || !conn.handoff_boundary()
        || conn.handoff_limits().is_none()
        || conn.handoff_output() != Output::Application
        || conn
            .record_layer
            .handoff_progress()
            .is_none()
    {
        return Err(Error::Busy);
    }
    let before = conn.sendable_tls.len();
    conn.refresh_traffic_keys()
        .map_err(|_| Error::Busy)?;
    if conn.sendable_tls.len() != before + UPDATE_SIZE {
        return Err(Error::Invalid);
    }
    conn.handoff_output = Output::Request;
    Ok(())
}

impl BufferSizes {
    /// Largest allowed limits. Each worker may authorize a smaller profile.
    pub const MAX: Self = Self {
        partial_record: HEADER_SIZE + MAX_CIPHERTEXT - 1,
        unread_plaintext: 16 * 1024,
        pending_tls: DEFAULT_BUFFER_LIMIT,
    };

    pub(crate) fn checked(self) -> Result<Self, Error> {
        if self.fits(Self::MAX) {
            Ok(self)
        } else {
            Err(Error::Profile)
        }
    }

    pub(crate) fn measure<D>(conn: &ConnectionCommon<D>) -> Self {
        Self {
            partial_record: conn.handoff_fragment().len(),
            unread_plaintext: conn.received_plaintext.len(),
            pending_tls: conn.sendable_tls.len() + conn.handoff_reply().len(),
        }
    }

    fn fits(self, cap: Self) -> bool {
        self.partial_record <= cap.partial_record
            && self.unread_plaintext <= cap.unread_plaintext
            && self.pending_tls <= cap.pending_tls
    }

    // Only called after all three sizes have passed their independent caps.
    fn total(self) -> usize {
        self.partial_record + self.unread_plaintext + self.pending_tls
    }

    pub(super) fn overhead(self) -> usize {
        if self == Self::default() {
            return 0;
        }
        // Profile limits, actual counts, then the protected queue block.
        2 * LENGTHS + NONCE_LEN + self.total() + TAG_LEN
    }

    pub(super) fn encode(self, output: &mut Vec<u8>) {
        for count in [self.partial_record, self.unread_plaintext, self.pending_tls] {
            (count as u32).encode(output);
        }
    }

    fn read(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let mut count = || {
            u32::read(reader)
                .map(|n| n as usize)
                .map_err(|_| Error::Invalid)
        };
        Ok(Self {
            partial_record: count()?,
            unread_plaintext: count()?,
            pending_tls: count()?,
        })
    }
}

// One incomplete TLS 1.3 outer record. Fully received records must be
// processed by their current owner. Never guess at a parser boundary.
fn partial(bytes: &[u8]) -> bool {
    const PREFIX: [u8; 3] = [23, 3, 3];
    if bytes.len() < PREFIX.len() {
        return PREFIX.starts_with(bytes);
    }
    if !bytes.starts_with(&PREFIX) {
        return false;
    }
    if bytes.len() < HEADER_SIZE {
        return bytes.len() == 3 || usize::from(bytes[3]) <= MAX_CIPHERTEXT >> 8;
    }
    let payload = usize::from(u16::from_be_bytes([bytes[3], bytes[4]]));
    (TAG_LEN + 1..=MAX_CIPHERTEXT).contains(&payload) && bytes.len() < HEADER_SIZE + payload
}

/// Temporary application data is wiped if either worker declines, the
/// supervisor cancels, authentication fails or the control stream closes.
#[derive(Default)]
pub(crate) struct Pending {
    pub(super) sizes: BufferSizes,
    bytes: Zeroizing<Vec<u8>>,
}

impl Pending {
    pub(super) fn capture<D>(
        conn: &ConnectionCommon<D>,
        limits: BufferSizes,
    ) -> Result<Option<Self>, Error> {
        let sizes = BufferSizes::measure(conn);
        if !sizes.fits(limits) || !partial(conn.handoff_fragment()) {
            return Err(Error::Busy);
        }
        if limits == BufferSizes::default() {
            return Ok(None);
        }
        let mut bytes = Zeroizing::new(Vec::with_capacity(sizes.total()));
        bytes.extend_from_slice(conn.handoff_fragment());
        conn.received_plaintext
            .copy_pending(&mut bytes);
        conn.sendable_tls
            .copy_pending(&mut bytes);
        // The reply is already protected by rustls and precedes the
        // successor's own activation update. Rollback leaves it deferred.
        bytes.extend_from_slice(conn.handoff_reply());
        debug_assert_eq!(bytes.len(), sizes.total());
        Ok(Some(Self { sizes, bytes }))
    }

    pub(super) fn seal(mut self, key: &TransportKey, frame: &mut Vec<u8>) -> Result<(), Error> {
        self.sizes.encode(frame);
        // Bind counts and context. The existing state authenticator then
        // binds this entire sealed block to the same traffic state.
        let (nonce, tag) = key
            .key()
            .seal_in_place_separate_tag(Aad::from(frame.as_slice()), &mut self.bytes)
            .map_err(|_| Error::Invalid)?;
        frame.extend_from_slice(nonce.as_ref());
        frame.extend_from_slice(&self.bytes);
        frame.extend_from_slice(tag.as_ref());
        Ok(())
    }

    pub(super) fn open(
        limits: BufferSizes,
        key: &TransportKey,
        frame: &[u8],
        reader: &mut Reader<'_>,
    ) -> Result<Self, Error> {
        if limits == BufferSizes::default() {
            return Ok(Self::default());
        }
        let sizes = BufferSizes::read(reader)?;
        if !sizes.fits(limits) {
            return Err(Error::Invalid);
        }
        let aad = Aad::from(&frame[..reader.used()]);
        let nonce = Nonce::try_assume_unique_for_key(
            reader
                .take(NONCE_LEN)
                .ok_or(Error::Invalid)?,
        )
        .map_err(|_| Error::Invalid)?;
        let block = reader
            .take(sizes.total() + TAG_LEN)
            .ok_or(Error::Invalid)?;
        let mut bytes = Zeroizing::new(block.to_vec());
        let data = key
            .key()
            .open_in_place(nonce, aad, &mut bytes)
            .map_err(|_| Error::Invalid)?;
        if data.len() != sizes.total() || !partial(&data[..sizes.partial_record]) {
            return Err(Error::Invalid);
        }
        bytes.truncate(sizes.total());
        Ok(Self { sizes, bytes })
    }

    /// Called only after commit, source exit and fresh authorization.
    pub(crate) fn activate<D>(
        self,
        conn: &mut ConnectionCommon<D>,
        grant: &Grant,
    ) -> Result<(), Error> {
        grant.remaining()?;
        if BufferSizes::measure(conn) != BufferSizes::default() {
            return Err(Error::Invalid);
        }
        let (fragment, rest) = self
            .bytes
            .split_at(self.sizes.partial_record);
        let (unread, output) = rest.split_at(self.sizes.unread_plaintext);

        // Finish the original already-encrypted stream before the activation
        // KeyUpdate. Do not re-encrypt it or advance the write position again.
        conn.sendable_tls
            .append(output.to_vec());
        conn.refresh_traffic_keys()
            .map_err(|_| Error::Invalid)?;
        grant.remaining()?;

        // Publish plaintext only after the last fallible activation check.
        conn.restore_handoff_fragment(fragment);
        conn.received_plaintext
            .append(unread.to_vec());
        Ok(())
    }
}
