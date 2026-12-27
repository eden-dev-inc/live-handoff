use alloc::vec;

use super::*;
use crate::tls::rustls::ClientConnection;
use crate::tls::rustls::handoff::test::configs;
use crate::tls::rustls::sync::Arc;

fn fresh() -> ClientConnection {
    let (config, _) = configs(Vec::new());
    let mut conn =
        ClientConnection::new(Arc::new(config), "localhost".try_into().expect("DNS name"))
            .expect("connection");
    while conn.sendable_tls.pop().is_some() {}
    conn
}

#[test]
fn only_a_proper_prefix_of_a_supported_record_qualifies() {
    let mut record = vec![23, 3, 3, 0, 17];
    record.resize(HEADER_SIZE + 17, 0);
    for end in 0..record.len() {
        assert!(partial(&record[..end]));
    }
    assert!(!partial(&record));
    for bad in [
        &[22][..],
        &[23, 1],
        &[23, 3, 2],
        &[23, 3, 3, 66],
        &[23, 3, 3, 0, 16],
        &[23, 3, 3, 65, 1],
    ] {
        assert!(!partial(bad));
    }
    let mut max = vec![23, 3, 3, 65, 0];
    max.resize(BufferSizes::MAX.partial_record, 0);
    assert!(partial(&max));
    max.push(0);
    assert!(!partial(&max));
}

#[test]
fn protects_exact_cursors_and_leaves_the_original_untouched() {
    let mut conn = fresh();
    conn.restore_handoff_fragment(&[23, 3, 3]);
    conn.received_plaintext.append(b"discard/private-".to_vec());
    conn.received_plaintext.append(b"application-body".to_vec());
    conn.received_plaintext.consume_first_chunk(8);
    conn.sendable_tls.append(b"sent/pending-".to_vec());
    conn.sendable_tls.append(b"tail".to_vec());
    conn.sendable_tls.consume_first_chunk(5);
    let sizes = BufferSizes::measure(&conn);
    assert_eq!(
        sizes,
        BufferSizes {
            partial_record: 3,
            unread_plaintext: 24,
            pending_tls: 12
        }
    );
    let key = TransportKey::for_test();
    let mut frame = b"test context".to_vec();
    let prefix = frame.len();
    let data = Pending::capture(&conn, sizes)
        .expect("within limits")
        .expect("buffered");
    data.seal(&key, &mut frame).expect("sealed");
    assert!(!frame.windows(24).any(|w| w == b"private-application-body"));
    let open = |frame: &[u8]| {
        let mut reader = Reader::init(frame);
        reader.take(prefix).ok_or(Error::Invalid)?;
        Pending::open(sizes, &key, frame, &mut reader)
    };
    let restored = open(&frame).expect("authenticated");
    assert_eq!(restored.sizes, sizes);
    assert_eq!(
        restored.bytes.as_slice(),
        b"\x17\x03\x03private-application-bodypending-tail"
    );
    assert_eq!(BufferSizes::measure(&conn), sizes);
    assert_eq!(conn.received_plaintext.chunk(), Some(&b"private-"[..]));
    assert_eq!(conn.sendable_tls.chunk(), Some(&b"pending-"[..]));
    for end in 0..frame.len() {
        assert!(open(&frame[..end]).is_err());
    }
    for offset in 0..frame.len() {
        frame[offset] ^= 1;
        assert!(open(&frame).is_err());
        frame[offset] ^= 1;
    }
}

#[test]
fn refuses_over_budget_and_incomplete_or_ambiguous_input() {
    let mut conn = fresh();
    assert!(
        Pending::capture(&conn, BufferSizes::default())
            .expect("idle")
            .is_none()
    );
    let limits = BufferSizes {
        partial_record: 2,
        unread_plaintext: 1,
        pending_tls: 1,
    };
    conn.restore_handoff_fragment(&[23, 3]);
    conn.received_plaintext.append(vec![9]);
    conn.sendable_tls.append(vec![8]);
    assert!(Pending::capture(&conn, limits).is_ok());
    for cap in [
        BufferSizes {
            partial_record: 1,
            ..limits
        },
        BufferSizes {
            unread_plaintext: 0,
            ..limits
        },
        BufferSizes {
            pending_tls: 0,
            ..limits
        },
    ] {
        assert!(matches!(Pending::capture(&conn, cap), Err(Error::Busy)));
        assert_eq!(BufferSizes::measure(&conn), limits);
    }
    for cap in [
        BufferSizes {
            partial_record: usize::MAX,
            ..limits
        },
        BufferSizes {
            unread_plaintext: usize::MAX,
            ..limits
        },
        BufferSizes {
            pending_tls: usize::MAX,
            ..limits
        },
    ] {
        assert_eq!(cap.checked(), Err(Error::Profile));
    }
    for bad in [
        vec![22],
        vec![23, 3, 3, 0, 1],
        vec![23, 3, 3, 0, 17].into_iter().chain([0; 17]).collect(),
    ] {
        let mut other = fresh();
        other.restore_handoff_fragment(&bad);
        assert!(matches!(
            Pending::capture(&other, BufferSizes::MAX),
            Err(Error::Busy)
        ));
    }
}

#[test]
fn inclusive_maximum_round_trips_and_an_extra_byte_refuses() {
    let mut conn = fresh();
    let caps = BufferSizes::MAX;
    let mut fragment = vec![23, 3, 3, 65, 0];
    fragment.resize(caps.partial_record, 0x63);
    conn.restore_handoff_fragment(&fragment);
    conn.received_plaintext
        .append(vec![1; caps.unread_plaintext]);
    conn.sendable_tls.append(vec![2; caps.pending_tls]);
    let key = TransportKey::for_test();
    let mut frame = Vec::new();
    caps.encode(&mut frame);
    Pending::capture(&conn, caps)
        .expect("exact limits")
        .expect("buffered")
        .seal(&key, &mut frame)
        .expect("seal");
    assert_eq!(frame.len(), caps.overhead());
    assert_eq!(frame.len(), 98_616);
    let mut reader = Reader::init(&frame);
    assert_eq!(BufferSizes::read(&mut reader), Ok(caps));
    let restored = Pending::open(caps, &key, &frame, &mut reader).expect("bounded");
    assert_eq!(restored.sizes, caps);
    assert_eq!(reader.used(), frame.len());
    assert_eq!(restored.bytes.len(), caps.total());
    conn.sendable_tls.append(vec![1]);
    assert!(matches!(Pending::capture(&conn, caps), Err(Error::Busy)));
}

#[test]
fn bounded_envelope_rejects_oversize_counts_before_reserving() {
    let key = TransportKey::for_test();
    let mut bytes = [0u8; LENGTHS];
    for i in 0..3 {
        bytes[4 * i..4 * i + 4].fill(0xff);
        let mut reader = Reader::init(&bytes);
        assert!(matches!(
            Pending::open(BufferSizes::MAX, &key, &bytes, &mut reader),
            Err(Error::Invalid)
        ));
        assert_eq!(reader.used(), LENGTHS);
        bytes.fill(0);
    }
    let idle = fresh();
    let mut frame = Vec::new();
    Pending::capture(&idle, BufferSizes::MAX)
        .expect("profile")
        .expect("buffered")
        .seal(&key, &mut frame)
        .expect("sealed empty");
    assert_eq!(frame.len(), LENGTHS + NONCE_LEN + TAG_LEN);
    let mut reader = Reader::init(&frame);
    assert!(
        Pending::open(BufferSizes::MAX, &key, &frame, &mut reader)
            .expect("empty")
            .bytes
            .is_empty()
    );
}

#[test]
fn update_policy_preserves_legacy_bounds_and_rejects_ambiguous_progress() {
    assert!(BufferPolicy::new(BufferSizes::default(), true).is_err());
    assert!(BufferPolicy::new(BufferSizes::MAX, true).is_ok());
    assert_eq!(UPDATE_SIZE, 27);
    assert_eq!(
        [
            Output::Application,
            Output::Request,
            Output::Reply,
            Output::Unsupported
        ]
        .map(|kind| kind as usize),
        [0, 1, 2, 3]
    );
    for kind in [Output::Application, Output::Request, Output::Reply] {
        let mut encoded = Vec::new();
        kind.encode(&mut encoded).expect("known type");
        let mut reader = Reader::init(&encoded);
        assert_eq!(Output::read(&mut reader), Ok(kind));
        assert_eq!(reader.used(), 1);
    }
    assert_eq!(
        Output::Unsupported.encode(&mut Vec::new()),
        Err(Error::Busy)
    );
    for bad in [&[][..], &[3], &[u8::MAX]] {
        assert_eq!(Output::read(&mut Reader::init(bad)), Err(Error::Invalid));
    }
    assert!(!Output::Application.valid(1, 0));
    assert!(Output::Application.valid(0, 0));
    assert!(Output::Request.valid(1, 0));
    assert!(!Output::Request.valid(0, 0));
    assert!(!Output::Reply.valid(UPDATE_SIZE - 1, 0));
    assert!(Output::Reply.valid(UPDATE_SIZE, 0));
    for kind in [Output::Request, Output::Reply] {
        assert!(!kind.valid(UPDATE_SIZE, 1));
    }
    assert!(!Output::Unsupported.valid(0, 0));
    assert!(Output::Application.valid(1, u64::MAX));
    assert!(Output::Reply.valid(UPDATE_SIZE + 1, 0));
    for kind in [Output::Request, Output::Reply, Output::Unsupported] {
        assert!(!kind.valid(usize::MAX, u64::MAX));
    }
}
