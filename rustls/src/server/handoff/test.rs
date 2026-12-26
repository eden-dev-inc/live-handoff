use alloc::vec;
use core::time::Duration;
use std::time::Instant;

use pki_types::DnsName;

use super::*;
use crate::ClientConnection;
use crate::handoff::TransportKey;
use crate::handoff::test::{IDENTITY, configs, sockets};

fn grant(source: &Server) -> Grant {
    let worker = Worker {
        pid: std::process::id(),
        executable_sha256: [0; 32],
        certificate_sha256: [0; 32],
    };
    Grant {
        source: worker,
        successor: worker,
        operation: [2; 32],
        socket_cookie: source.socket_cookie(),
        policy: [1; 32],
        client_sha256: digest(&IDENTITY.get_client_chain()[0]),
        deadline: Instant::now() + Duration::from_secs(5),
    }
}

#[test]
fn damaged_or_incompatible_transfers_leave_the_source_intact() {
    let (client, config) = configs(vec![]);
    let name = DnsName::try_from("localhost").expect("name");
    let profile = Profile::new(config, name.clone(), [1; 32]).expect("profile");
    let (socket, tcp) = sockets();
    let peer = std::thread::spawn(move || {
        let conn =
            ClientConnection::new(Arc::new(client), ServerName::DnsName(name)).expect("client");
        let mut stream = StreamOwned::new(conn, socket);
        stream.write_all(b"a").expect("request");
        stream.flush().expect("sent");
        let mut response = [0];
        stream
            .read_exact(&mut response)
            .expect("response");
        assert_eq!(&response, b"b");
    });
    let duplicate = tcp
        .try_clone()
        .expect("dormant descriptor");
    let mut source = Server::new(profile.clone(), tcp).expect("source");
    let mut request = [0];
    source
        .read_exact(&mut request)
        .expect("request");
    assert_eq!(&request, b"a");

    let grant = grant(&source);
    let key = TransportKey::for_test();
    let frame = state::capture(&source, &grant)
        .expect("idle")
        .seal(&key)
        .expect("wrapped");
    let refuse = |key: &TransportKey, bytes: &[u8]| {
        let mut target = Server::new(
            profile.clone(),
            duplicate
                .try_clone()
                .expect("duplicate"),
        )
        .expect("target");
        assert!(state::restore(&mut target, &grant, key, bytes).is_err());
        assert!(target.connection().is_handshaking());
    };
    refuse(&TransportKey::for_test(), &frame);
    for end in [0, 3, 20, frame.len() - 1] {
        refuse(&key, &frame[..end]);
    }
    for offset in [3, 4, 11, 37, frame.len() - 1] {
        let mut changed = frame.clone();
        changed[offset] ^= 1;
        refuse(&key, &changed);
    }
    let mut extra = frame;
    extra.push(0);
    refuse(&key, &extra);
    refuse(&key, &vec![0; crate::handoff::state::MAX_SIZE + 1]);

    source
        .stream
        .conn
        .writer()
        .write_all(b"b")
        .expect("enqueue");
    assert!(matches!(state::capture(&source, &grant), Err(Error::Busy)));
    // The same pending bytes qualify with an explicit limit. Protocol
    // output mixed into the queue must still refuse without consuming it.
    source.profile.buffers = BufferPolicy::new(BufferSizes::MAX, false).expect("limits");
    assert!(state::capture(&source, &grant).is_ok());
    source
        .stream
        .conn
        .refresh_traffic_keys()
        .expect("control");
    let before = source.buffered();
    assert!(matches!(state::capture(&source, &grant), Err(Error::Busy)));
    assert_eq!(source.buffered(), before);
    source.profile.buffers = BufferPolicy::new(BufferSizes::MAX, true).expect("updates");
    assert!(matches!(state::capture(&source, &grant), Err(Error::Busy)));
    assert_eq!(source.buffered(), before);
    source.flush().expect("reply");
    peer.join().expect("peer");
}

#[test]
fn a_short_write_retains_only_the_unsent_update_suffix() {
    let (client, config) = configs(vec![]);
    let name = DnsName::try_from("localhost").expect("name");
    let profile = Profile::new(config, name.clone(), [1; 32])
        .expect("profile")
        .with_key_update_handoff(BufferSizes::MAX)
        .expect("updates");
    let (socket, tcp) = sockets();
    let peer = std::thread::spawn(move || {
        let conn =
            ClientConnection::new(Arc::new(client), ServerName::DnsName(name)).expect("client");
        let mut stream = StreamOwned::new(conn, socket);
        stream.write_all(b"a").expect("request");
        stream.flush().expect("sent");
        let mut response = [0; 2];
        stream
            .read_exact(&mut response)
            .expect("response");
        assert_eq!(&response, b"bc");
    });

    let duplicate = tcp.try_clone().expect("staging socket");
    let mut source = Server::new(profile.clone(), tcp).expect("source");
    assert_eq!(source.refresh_traffic_keys(), Err(Error::Busy));
    source
        .read_exact(&mut [0])
        .expect("request");
    let grant = grant(&source);
    source
        .stream
        .conn
        .writer()
        .write_all(b"b")
        .expect("app");
    let application = source.buffered().pending_tls;
    source
        .refresh_traffic_keys()
        .expect("request");
    assert_eq!(source.buffered().pending_tls, application + 27);
    assert!(state::capture(&source, &grant).is_ok());

    // Simulate a short write across a queue boundary, using the real
    // record writer. Only 14 bytes of the request remain in the queue.
    let mut prefix = vec![0; application + 13];
    let mut remaining = &mut prefix[..];
    while !remaining.is_empty() {
        let n = source
            .stream
            .conn
            .write_tls(&mut remaining)
            .expect("partial");
        assert_ne!(n, 0);
    }
    source
        .stream
        .sock
        .write_all(&prefix)
        .expect("prefix");
    assert_eq!(source.buffered().pending_tls, 14);
    let limits = |pending_tls| BufferSizes {
        pending_tls,
        ..BufferSizes::default()
    };
    source.profile = profile
        .clone()
        .with_key_update_handoff(limits(13))
        .expect("cap");
    assert!(matches!(state::capture(&source, &grant), Err(Error::Busy)));
    source.profile = profile
        .with_key_update_handoff(limits(14))
        .expect("exact");
    let key = TransportKey::for_test();
    let frame = state::capture(&source, &grant)
        .expect("capture")
        .seal(&key)
        .expect("seal");
    let mut staged = Server::new(source.profile.clone(), duplicate).expect("staging");
    let pending = state::restore(&mut staged, &grant, &key, &frame).expect("stage");
    assert!(!staged.connection().wants_write());
    drop((pending, staged));
    assert_eq!(source.buffered().pending_tls, 14);
    source
        .flush()
        .expect("original finishes the update");
    source
        .write_all(b"c")
        .expect("after update");
    source.flush().expect("reply");
    peer.join().expect("peer");
}
