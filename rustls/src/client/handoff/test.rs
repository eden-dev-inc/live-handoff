use alloc::vec;
use core::time::Duration;
use std::time::Instant;

use super::*;
use crate::handoff::CLEARED;
use crate::handoff::test::{IDENTITY, configs, sockets};

fn cleared() -> usize {
    CLEARED.with(|count| count.get())
}

#[test]
fn client_retains_per_connection_limits_and_clears_transfer_buffers() {
    let staple = b"opaque test staple";
    let (mut config, mut server) = configs(staple.to_vec());
    config.max_fragment_size = Some(256);
    server.send_tls13_tickets = 2;
    let (socket, accepted) = sockets();
    let peer = std::thread::spawn(move || {
        let conn = ServerConnection::new(Arc::new(server)).expect("server");
        let mut stream = StreamOwned::new(conn, accepted);
        let mut request = [0];
        stream
            .read_exact(&mut request)
            .expect("first");
        assert_eq!(request, [1]);
        stream.write_all(b"a").expect("reply");
        stream.flush().expect("flush");
        stream
            .read_exact(&mut request)
            .expect("after refusal");
        assert_eq!(request, [2]);
    });
    let profile = Profile::new(
        config,
        DnsName::try_from("localhost").expect("name"),
        [1; 32],
    )
    .expect("profile");
    let mut original = Client::new(profile.clone(), socket).expect("original");
    original
        .write_all(&[1])
        .expect("request");
    original.flush().expect("flush");
    let mut reply = [0];
    original
        .read_exact(&mut reply)
        .expect("reply");
    assert_eq!(reply, *b"a");

    // Exercise the private codec in isolation. The process-level fixture
    // independently checks real grants, peer identity and the exit barrier.
    let worker = Worker {
        pid: std::process::id(),
        executable_sha256: [0; 32],
        certificate_sha256: [0; 32],
    };
    let grant = Grant {
        connection: ConnectionGrant {
            source: worker,
            successor: worker,
            operation: [2; 32],
            socket_cookie: original.socket_cookie(),
            policy: [1; 32],
            client_sha256: digest(&IDENTITY.get_client_chain()[0]),
            deadline: Instant::now() + Duration::from_secs(5),
        },
        server_sha256: digest(&IDENTITY.get_chain()[0]),
    };
    let limits = [2, 0, 1, 0];
    original
        .stream
        .conn
        .restore_handoff_limits(limits)
        .expect("reduced allowance");
    let progress = original
        .connection()
        .record_layer
        .handoff_progress()
        .expect("progress");
    assert!(progress.0 > 0 && progress.1 > 0 && progress.0 != progress.1);
    assert_eq!(
        original
            .connection()
            .tls13_tickets_received(),
        2
    );
    assert_eq!(
        original
            .checked_auth()
            .expect("client auth")
            .ocsp,
        staple
    );

    let start = cleared();
    let key = TransportKey::for_test();
    assert_eq!(cleared(), start + 1);
    let frame = original
        .capture(&grant)
        .expect("idle")
        .seal(&key)
        .expect("wrapped");
    assert_eq!(cleared(), start + 2);
    let (mut staged, _) =
        Client::restore(&profile, &grant, &key, &frame, &|_| true).expect("staged");
    assert_eq!(cleared(), start + 3);
    assert_eq!(staged.record_layer.handoff_progress(), Some(progress));
    assert_eq!(staged.handoff_limits(), Some(limits));
    assert!(
        staged
            .restore_handoff_limits([u8::MAX; 4])
            .is_none()
    );
    assert_eq!(staged.handoff_limits(), Some(limits));
    assert_eq!(staged.tls13_tickets_received(), 2);
    assert_eq!(
        staged
            .core
            .data
            .handoff
            .as_deref()
            .expect("verified")
            .ocsp,
        staple
    );
    assert_eq!(
        staged
            .negotiated_key_exchange_group()
            .map(|g| g.name()),
        original
            .connection()
            .negotiated_key_exchange_group()
            .map(|g| g.name())
    );
    assert!(
        !staged.wants_write(),
        "a restored client must never queue another ClientHello"
    );
    drop(staged);

    assert!(matches!(
        Client::restore(&profile, &grant, &key, &frame, &|_| false),
        Err(Error::Unauthorized)
    ));
    assert_eq!(cleared(), start + 4);
    let mut damaged = frame;
    *damaged.last_mut().expect("tag") ^= 1;
    assert!(matches!(
        Client::restore(&profile, &grant, &key, &damaged, &|_| true),
        Err(Error::Invalid)
    ));
    assert_eq!(cleared(), start + 5);

    original
        .stream
        .conn
        .core
        .data
        .handoff
        .as_mut()
        .expect("enrolled")
        .ocsp = vec![0; MAX_STAPLE + 1];
    assert!(matches!(original.capture(&grant), Err(Error::Profile)));
    assert_eq!(
        original
            .connection()
            .record_layer
            .handoff_progress(),
        Some(progress)
    );
    original
        .write_all(&[2])
        .expect("original remains usable");
    original.flush().expect("flush");
    peer.join().expect("upstream");
}
