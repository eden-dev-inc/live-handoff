//! Server-only checks for the original server format.

use super::{Authenticated, Error, Grant, Profile, Server};
use crate::tls::rustls::handoff::TransportKey;
use crate::tls::rustls::handoff::buffers::Pending;
use crate::tls::rustls::handoff::state::{Context, Outgoing};
use crate::tls::rustls::server::server_conn::EarlyDataState;
use crate::tls::rustls::server::tls13;

impl Profile {
    fn context(&self, grant: &Grant) -> Context<'_> {
        Context {
            name: &self.name,
            alpn: &self.config.alpn_protocols[0],
            max_fragment_size: self.config.max_fragment_size,
            provider: &self.config.provider,
            peer_sha256: grant.client_sha256,
            buffers: self.buffers,
        }
    }
}

pub(super) fn capture<'a>(server: &'a Server, grant: &Grant) -> Result<Outgoing<'a>, Error> {
    let conn = server.connection();
    let data = &conn.core.data;
    if data.early_data_offered
        || !matches!(data.early_data, EarlyDataState::Rejected)
        || data.received_resumption_data.is_some()
        || !data.resumption_data.is_empty()
        || conn.is_handshaking()
    {
        return Err(Error::Busy);
    }
    server.check_negotiation().map_err(|_| Error::Profile)?;
    server.profile.context(grant).capture(conn, |_| {})
}

pub(super) fn restore(
    server: &mut Server,
    grant: &Grant,
    key: &TransportKey,
    frame: &[u8],
) -> Result<Pending, Error> {
    let core = &mut server.stream.conn.core;
    let (traffic, (), pending) =
        server
            .profile
            .context(grant)
            .restore(&mut core.common_state, key, frame, |_| Ok(()))?;
    core.data.sni = Some(server.profile.name.clone());
    core.data.early_data = EarlyDataState::Rejected;
    core.state = Ok(tls13::resume(traffic, Authenticated(())));
    Ok(pending)
}
