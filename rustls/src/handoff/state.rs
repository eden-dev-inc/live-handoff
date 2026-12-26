//! Versioned, bounded metadata shared by both application roles.
//! The expected role is local. Never choose a role from the received bytes.

use alloc::vec::Vec;

use pki_types::DnsName;

use super::buffers::{BufferPolicy, Output, Pending};
use super::{BufferSizes, Error, TLS13_AES_128_GCM_SHA256, TransportKey, digest};
use crate::common_state::{HandshakeKind, KxState, Side};
use crate::crypto::CryptoProvider;
use crate::msgs::codec::{Codec, Reader};
use crate::msgs::enums::NamedGroup;
use crate::msgs::handshake::{CERTIFICATE_MAX_SIZE_LIMIT, CertificateChain, ProtocolName};
use crate::tls13::key_schedule::KeyScheduleTraffic;
use crate::{CommonState, ConnectionCommon, ProtocolVersion};

// Each role has a fixed header and a bounded certificate chain. Only the
// client also needs the exact staple passed to its upstream verifier.
pub(crate) const MAX_STAPLE: usize = 16 * 1024;
pub(crate) const MAX_SIZE: usize = CERTIFICATE_MAX_SIZE_LIMIT + 1024;

pub(super) fn frame_limit(side: Side, buffers: BufferPolicy) -> usize {
    let base = match side {
        Side::Server => MAX_SIZE,
        Side::Client => MAX_SIZE + MAX_STAPLE,
    };
    base + buffers.limits.overhead() + usize::from(buffers.updates)
}

pub(crate) struct Outgoing<'a> {
    metadata: Vec<u8>,
    pending: Option<Pending>,
    limit: usize,
    traffic: &'a KeyScheduleTraffic,
}

impl Outgoing<'_> {
    pub(crate) fn seal(mut self, key: &TransportKey) -> Result<Vec<u8>, Error> {
        if let Some(pending) = self.pending {
            pending.seal(key, &mut self.metadata)?;
        }
        self.traffic
            .seal_handoff(key, &mut self.metadata)
            .ok_or(Error::Invalid)?;
        if self.metadata.len() > self.limit {
            return Err(Error::Invalid);
        }
        Ok(self.metadata)
    }
}

pub(crate) struct Context<'a> {
    pub(crate) name: &'a DnsName<'static>,
    pub(crate) alpn: &'a [u8],
    pub(crate) max_fragment_size: Option<usize>,
    pub(crate) provider: &'a CryptoProvider,
    pub(crate) peer_sha256: [u8; 32],
    pub(crate) buffers: BufferPolicy,
}

impl Context<'_> {
    fn prefix(&self, side: Side) -> Vec<u8> {
        let header = match side {
            Side::Server => b"RLS\x01S\x03\x04AWS-LC\x13\x01",
            Side::Client => b"RLS\x01C\x03\x04AWS-LC\x13\x01",
        };
        let mut bytes = header.to_vec();
        // Idle profiles retain the original wire format byte for byte.
        // A buffered profile binds its exact caps even with empty queues.
        if self.buffers.limits != BufferSizes::default() {
            bytes[3] = if self.buffers.updates { 3 } else { 2 };
            self.buffers.limits.encode(&mut bytes);
        }
        let name = self.name.as_ref().as_bytes();
        (name.len() as u16).encode(&mut bytes);
        bytes.extend_from_slice(name);
        ProtocolName::from(self.alpn.to_vec()).encode(&mut bytes);
        (self
            .max_fragment_size
            .unwrap_or_default() as u32)
            .encode(&mut bytes);
        bytes
    }

    pub(crate) fn capture<'a, D>(
        &self,
        conn: &'a ConnectionCommon<D>,
        extend: impl FnOnce(&mut Vec<u8>),
    ) -> Result<Outgoing<'a>, Error> {
        if !conn.handoff_boundary() {
            return Err(Error::Busy);
        }
        let limits = conn
            .handoff_limits()
            .ok_or(Error::Busy)?;
        let chain = conn
            .peer_certificates
            .as_ref()
            .ok_or(Error::Unauthorized)?;
        if chain
            .first()
            .map(|cert| digest(cert.as_ref()))
            != Some(self.peer_sha256)
        {
            return Err(Error::Unauthorized);
        }
        let traffic = conn
            .core
            .state
            .as_ref()
            .ok()
            .and_then(|state| state.handoff_schedule())
            .ok_or(Error::Busy)?;
        let group = conn
            .negotiated_key_exchange_group()
            .ok_or(Error::Profile)?;
        let (read, write) = conn
            .record_layer
            .handoff_progress()
            .ok_or(Error::Busy)?;
        let output = conn.handoff_output();
        if self.buffers.updates {
            if !output.valid(BufferSizes::measure(conn).pending_tls, write) {
                return Err(Error::Busy);
            }
        } else if output != Output::Application {
            return Err(Error::Busy);
        }
        let pending = Pending::capture(conn, self.buffers.limits)?;
        let mut metadata = self.prefix(conn.side);
        extend(&mut metadata);
        group.name().encode(&mut metadata);
        read.encode(&mut metadata);
        write.encode(&mut metadata);
        if self.buffers.updates {
            output.encode(&mut metadata)?;
        }
        metadata.extend_from_slice(&limits);
        chain.encode(&mut metadata);
        Ok(Outgoing {
            metadata,
            pending,
            traffic,
            limit: frame_limit(conn.side, self.buffers),
        })
    }

    pub(crate) fn restore<T>(
        &self,
        common: &mut CommonState,
        key: &TransportKey,
        frame: &[u8],
        extra: impl FnOnce(&mut Reader<'_>) -> Result<T, Error>,
    ) -> Result<(KeyScheduleTraffic, T, Pending), Error> {
        if frame.len() > frame_limit(common.side, self.buffers) {
            return Err(Error::Invalid);
        }
        let mut reader = Reader::init(frame);
        let expected = self.prefix(common.side);
        if reader.take(expected.len()) != Some(expected.as_slice()) {
            return Err(Error::Profile);
        }
        let context = extra(&mut reader)?;
        let group = NamedGroup::read(&mut reader).map_err(|_| Error::Invalid)?;
        let group = self
            .provider
            .kx_groups
            .iter()
            .find(|candidate| {
                candidate.name() == group && candidate.usable_for_version(ProtocolVersion::TLSv1_3)
            })
            .ok_or(Error::Profile)?;
        let read = u64::read(&mut reader).map_err(|_| Error::Invalid)?;
        let write = u64::read(&mut reader).map_err(|_| Error::Invalid)?;
        let output = if self.buffers.updates {
            Some(Output::read(&mut reader)?)
        } else {
            None
        };
        let limits = reader
            .take(4)
            .ok_or(Error::Invalid)?
            .try_into()
            .map_err(|_| Error::Invalid)?;
        let chain = CertificateChain::read(&mut reader).map_err(|_| Error::Invalid)?;
        if chain
            .first()
            .map(|cert| digest(cert.as_ref()))
            != Some(self.peer_sha256)
        {
            return Err(Error::Unauthorized);
        }
        let pending = Pending::open(self.buffers.limits, key, frame, &mut reader)?;
        if output.is_some_and(|kind| !kind.valid(pending.sizes.pending_tls, write)) {
            return Err(Error::Invalid);
        }
        let suite = TLS13_AES_128_GCM_SHA256
            .tls13()
            .ok_or(Error::Profile)?;

        // This connection was created inside receive and has never driven I/O.
        // A failure at any point drops it without returning a serving owner.
        let traffic = KeyScheduleTraffic::open_handoff(
            key,
            &frame[..reader.used()],
            reader.rest(),
            suite,
            common,
        )
        .ok_or(Error::Invalid)?;
        common
            .record_layer
            .resume_handoff(read, write)
            .ok_or(Error::Invalid)?;
        common
            .restore_handoff_limits(limits)
            .ok_or(Error::Invalid)?;
        common.negotiated_version = Some(ProtocolVersion::TLSv1_3);
        common.suite = Some(TLS13_AES_128_GCM_SHA256);
        common.handshake_kind = Some(HandshakeKind::Full);
        common.kx_state = KxState::Complete(*group);
        common.alpn_protocol = Some(ProtocolName::from(self.alpn.to_vec()));
        common.peer_certificates = Some(chain.into_owned());
        common.may_send_application_data = true;
        common.may_receive_application_data = true;
        Ok((traffic, context, pending))
    }
}
