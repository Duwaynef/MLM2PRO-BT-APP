use std::sync::Arc;
use std::time::Duration;

use crypto_box::aead::Aead;
use crypto_box::{PublicKey, SalsaBox, SecretKey};
use rand::rngs::OsRng;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

use super::handshake::{
    parse_ready, BOX_PREFIX_HELLO, BOX_PREFIX_INITIATE, BOX_PREFIX_READY, BOX_PREFIX_VOUCH,
    BOX_PREFIX_WELCOME, COOKIE_LEN, HELLO_NAME, INITIATE_NAME, LONG_NONCE_LEN, WELCOME_NAME,
};
use super::zmtp::{
    build_greeting, build_ping, build_pong, command_plaintext, decode_frame, encode_frame,
    parse_properties, validate_greeting, zmtp_property, PING_NAME, PING_TTL_DECISEC, PONG_NAME,
    READY_NAME, ZMTP_FLAG_COMMAND, ZMTP_FLAG_LONG, ZMTP_FLAG_MORE, ZMTP_GREETING_LEN,
    ZMTP_MAJOR_VERSION, ZMTP_MAX_FRAME, ZMTP_SIGNATURE,
};
use super::{
    box_nonce, generate_curve_client_pair, generate_keypair, key_bytes, random_bytes, z85_decode,
    z85_encode, CurveDealer, CurveError, BOX_PREFIX_MSG_CLIENT, BOX_PREFIX_MSG_SERVER,
    CURVE_KEY_LEN, MESSAGE_NAME, SHORT_NONCE_LEN,
};

// -- framing -------------------------------------------------------------

#[test]
fn frame_short_roundtrip() {
    let frame = encode_frame(0x00, b"hello");
    assert_eq!(frame, vec![0x00, 0x05, b'h', b'e', b'l', b'l', b'o']);

    let decoded = decode_frame(&frame).expect("decode").expect("complete");
    assert_eq!(decoded.flags, 0x00);
    assert_eq!(decoded.body, b"hello");
    assert_eq!(decoded.total, frame.len());
}

#[test]
fn frame_long_roundtrip() {
    let body = vec![0xABu8; 300];
    let frame = encode_frame(ZMTP_FLAG_COMMAND, &body);
    assert_eq!(frame[0], ZMTP_FLAG_COMMAND | ZMTP_FLAG_LONG);
    assert_eq!(
        u64::from_be_bytes(frame[1..9].try_into().expect("size")) as usize,
        300
    );

    let decoded = decode_frame(&frame).expect("decode").expect("complete");
    assert_eq!(decoded.flags, ZMTP_FLAG_COMMAND | ZMTP_FLAG_LONG);
    assert_eq!(decoded.body, body);
    assert_eq!(decoded.total, frame.len());
}

#[test]
fn frame_partial_and_oversize() {
    assert!(decode_frame(&[]).expect("decode").is_none());
    assert!(decode_frame(&[0x00]).expect("decode").is_none());
    assert!(decode_frame(&[0x00, 0x04, 1, 2]).expect("decode").is_none());

    let mut big = vec![ZMTP_FLAG_LONG];
    big.extend_from_slice(&((2 * ZMTP_MAX_FRAME) as u64).to_be_bytes());
    assert!(decode_frame(&big).is_err());
}

// -- metadata / greeting -------------------------------------------------

#[test]
fn zmtp_metadata_properties() {
    let mut metadata = zmtp_property(b"Socket-Type", b"DEALER");
    metadata.extend_from_slice(&zmtp_property(b"Identity", b""));

    let props = parse_properties(&metadata).expect("parse");
    assert_eq!(props.len(), 2);
    assert_eq!(props[0].0, "Socket-Type");
    assert_eq!(props[0].1, b"DEALER");
    assert_eq!(props[1].0, "Identity");
    assert!(props[1].1.is_empty());

    // A truncated property list must be rejected, not panic.
    assert!(parse_properties(&metadata[..metadata.len() - 2]).is_err());
}

#[test]
fn greeting_shape_and_validation() {
    let greeting = build_greeting();
    assert_eq!(greeting.len(), ZMTP_GREETING_LEN);
    assert_eq!(greeting[0], ZMTP_SIGNATURE);
    assert_eq!(greeting[9], 0x7F);
    assert_eq!(greeting[10], ZMTP_MAJOR_VERSION);
    assert_eq!(&greeting[12..17], b"CURVE");
    validate_greeting(&greeting).expect("own greeting must validate");

    let mut bad = greeting;
    bad[12] = b'N';
    assert!(validate_greeting(&bad).is_err());

    let mut bad = greeting;
    bad[0] = 0x00;
    assert!(validate_greeting(&bad).is_err());
}

#[test]
fn nonce_prefixes_are_24_bytes() {
    for (prefix, suffix) in [
        (BOX_PREFIX_HELLO, &[0u8; 8][..]),
        (BOX_PREFIX_WELCOME, &[0u8; 16][..]),
        (BOX_PREFIX_INITIATE, &[0u8; 8][..]),
        (BOX_PREFIX_VOUCH, &[0u8; 16][..]),
        (BOX_PREFIX_READY, &[0u8; 8][..]),
        (BOX_PREFIX_MSG_CLIENT, &[0u8; 8][..]),
        (BOX_PREFIX_MSG_SERVER, &[0u8; 8][..]),
    ] {
        let nonce = box_nonce(prefix, suffix).expect("nonce");
        let expected: Vec<u8> = [prefix, suffix].concat();
        assert_eq!(nonce.as_slice(), expected.as_slice());
    }
    assert!(box_nonce(b"too-long-prefix-here!", &[0u8; 8][..]).is_err());
}

// -- loopback mock CurveZMQ server helpers -------------------------------

#[derive(Default)]
struct ServerLog {
    cookie_len: usize,
    socket_type: String,
    vouch_ok: bool,
    received: Vec<Vec<u8>>,
    pongs: Vec<Vec<u8>>,
    pings: Vec<Vec<u8>>,
    ping_ttls: Vec<u16>,
}

pub(crate) struct AcceptedCurve {
    pub(crate) stream: TcpStream,
    pub(crate) curve_box: SalsaBox,
    pub(crate) cookie_len: usize,
    pub(crate) socket_type: String,
    pub(crate) vouch_ok: bool,
}

pub(crate) async fn read_n(stream: &mut TcpStream, n: usize) -> Vec<u8> {
    let mut buf = vec![0u8; n];
    stream.read_exact(&mut buf).await.expect("read_exact");
    buf
}

pub(crate) async fn read_frame_raw(stream: &mut TcpStream) -> (u8, Vec<u8>) {
    let head = read_n(stream, 1).await;
    let flags = head[0];
    let size = if flags & ZMTP_FLAG_LONG != 0 {
        u64::from_be_bytes(read_n(stream, 8).await.try_into().expect("size")) as usize
    } else {
        read_n(stream, 1).await[0] as usize
    };
    (flags, read_n(stream, size).await)
}

/// Like [`read_frame_raw`], but a closed connection is `None` instead of a
/// panic: a scripted unit ends its script when the client goes away.
pub(crate) async fn read_frame_raw_opt(stream: &mut TcpStream) -> Option<(u8, Vec<u8>)> {
    let mut head = [0u8; 1];
    read_until_eof(stream, &mut head).await?;
    let flags = head[0];
    let size = if flags & ZMTP_FLAG_LONG != 0 {
        let mut buf = [0u8; 8];
        read_until_eof(stream, &mut buf).await?;
        u64::from_be_bytes(buf) as usize
    } else {
        let mut buf = [0u8; 1];
        read_until_eof(stream, &mut buf).await?;
        buf[0] as usize
    };
    let mut body = vec![0u8; size];
    read_until_eof(stream, &mut body).await?;
    Some((flags, body))
}

/// `read_exact`, but an early eof is `None` and any other error still panics.
async fn read_until_eof(stream: &mut TcpStream, buf: &mut [u8]) -> Option<()> {
    match stream.read_exact(buf).await {
        Ok(_) => Some(()),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => None,
        // A peer that goes away with bytes of ours still unread makes Windows
        // reset the connection instead of delivering a clean end; that is a
        // closed connection like any other here.
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
            ) =>
        {
            None
        }
        Err(e) => panic!("read_exact: {e}"),
    }
}

pub(crate) async fn write_frame_raw(stream: &mut TcpStream, flags: u8, body: &[u8]) {
    stream
        .write_all(&encode_frame(flags, body))
        .await
        .expect("write_frame");
}

pub(crate) fn unseal_server_message(box_: &SalsaBox, body: &[u8], prefix: &[u8]) -> Vec<u8> {
    let sealed_start = MESSAGE_NAME.len() + SHORT_NONCE_LEN;
    assert!(body.starts_with(MESSAGE_NAME));
    let nonce_bytes = &body[MESSAGE_NAME.len()..sealed_start];
    box_.decrypt(
        &box_nonce(prefix, nonce_bytes).expect("nonce"),
        &body[sealed_start..],
    )
    .expect("MESSAGE box")
}

pub(crate) async fn read_client_message(stream: &mut TcpStream, box_: &SalsaBox) -> Vec<u8> {
    let (_flags, body) = read_frame_raw(stream).await;
    unseal_server_message(box_, &body, BOX_PREFIX_MSG_CLIENT)
}

pub(crate) async fn send_message(
    stream: &mut TcpStream,
    box_: &SalsaBox,
    nonce: u64,
    plain: &[u8],
) {
    let sealed = box_
        .encrypt(
            &box_nonce(BOX_PREFIX_MSG_SERVER, &nonce.to_be_bytes()).expect("nonce"),
            plain,
        )
        .expect("scramble");
    let mut body = Vec::with_capacity(MESSAGE_NAME.len() + SHORT_NONCE_LEN + sealed.len());
    body.extend_from_slice(MESSAGE_NAME);
    body.extend_from_slice(&nonce.to_be_bytes());
    body.extend_from_slice(&sealed);
    write_frame_raw(stream, 0, &body).await;
}

/// Seal `plain` into a READY command body (nonce 1).
pub(crate) fn build_ready_body(curve_box: &SalsaBox, plain: &[u8]) -> Vec<u8> {
    let sealed = curve_box
        .encrypt(
            &box_nonce(BOX_PREFIX_READY, &1u64.to_be_bytes()).expect("nonce"),
            plain,
        )
        .expect("READY box");
    let mut body = Vec::with_capacity(READY_NAME.len() + SHORT_NONCE_LEN + sealed.len());
    body.extend_from_slice(READY_NAME);
    body.extend_from_slice(&1u64.to_be_bytes());
    body.extend_from_slice(&sealed);
    body
}

/// Shared mock CurveZMQ server handshake (`greeting -> HELLO -> WELCOME ->
/// INITIATE/VOUCH -> READY`) reused across all loopback transport tests.
pub(crate) async fn accept_curve_handshake(
    listener: &TcpListener,
    server_private: &SecretKey,
) -> AcceptedCurve {
    let (mut stream, _peer) = listener.accept().await.expect("accept");
    let server_public_bytes = key_bytes(server_private.public_key().as_bytes());

    // --- greeting -------------------------------------------------------
    let greeting = read_n(&mut stream, ZMTP_GREETING_LEN).await;
    assert_eq!(greeting[0], ZMTP_SIGNATURE);
    assert_eq!(&greeting[12..17], b"CURVE");
    stream.write_all(&build_greeting()).await.expect("greeting");

    // --- HELLO ----------------------------------------------------------
    let (flags, body) = read_frame_raw(&mut stream).await;
    assert_ne!(flags & ZMTP_FLAG_COMMAND, 0);
    assert_eq!(body.len(), 200);
    assert!(body.starts_with(HELLO_NAME));
    let cp = &body[80..112];
    let hello_sealed = &body[120..];
    let cp_public = PublicKey::from_slice(cp).expect("C'");
    let hello_box = SalsaBox::new(&cp_public, server_private);
    let hello_plain = hello_box
        .decrypt(
            &box_nonce(BOX_PREFIX_HELLO, &body[112..120]).expect("nonce"),
            hello_sealed,
        )
        .expect("HELLO box");
    assert_eq!(hello_plain, vec![0u8; 64]);

    // --- WELCOME --------------------------------------------------------
    let mut s2_rng = OsRng;
    let s2_private = SecretKey::generate(&mut s2_rng);
    let s2_public_bytes = key_bytes(s2_private.public_key().as_bytes());
    let long_nonce = random_bytes(LONG_NONCE_LEN);
    let cookie = random_bytes(COOKIE_LEN);
    let mut welcome_plain = Vec::with_capacity(CURVE_KEY_LEN + COOKIE_LEN);
    welcome_plain.extend_from_slice(&s2_public_bytes);
    welcome_plain.extend_from_slice(&cookie);
    let welcome_sealed = hello_box
        .encrypt(
            &box_nonce(BOX_PREFIX_WELCOME, &long_nonce).expect("nonce"),
            &welcome_plain[..],
        )
        .expect("WELCOME box");
    let mut welcome_body =
        Vec::with_capacity(WELCOME_NAME.len() + long_nonce.len() + welcome_sealed.len());
    welcome_body.extend_from_slice(WELCOME_NAME);
    welcome_body.extend_from_slice(&long_nonce);
    welcome_body.extend_from_slice(&welcome_sealed);
    write_frame_raw(&mut stream, ZMTP_FLAG_COMMAND, &welcome_body).await;

    // --- INITIATE + VOUCH -----------------------------------------------
    let (_flags, body) = read_frame_raw(&mut stream).await;
    assert!(body.starts_with(INITIATE_NAME));
    assert_eq!(&body[9..9 + COOKIE_LEN], cookie.as_slice());
    let curve_box = SalsaBox::new(&cp_public, &s2_private);
    let init_plain = curve_box
        .decrypt(
            &box_nonce(BOX_PREFIX_INITIATE, &body[105..113]).expect("nonce"),
            &body[113..],
        )
        .expect("INITIATE box");

    let vouch_plain = {
        let c_public = PublicKey::from_slice(&init_plain[..CURVE_KEY_LEN]).expect("C");
        let vouch_box = SalsaBox::new(&c_public, &s2_private);
        vouch_box
            .decrypt(
                &box_nonce(BOX_PREFIX_VOUCH, &init_plain[32..48]).expect("nonce"),
                &init_plain[48..128],
            )
            .expect("VOUCH box")
    };
    assert_eq!(&vouch_plain[..CURVE_KEY_LEN], cp);
    assert_eq!(
        &vouch_plain[CURVE_KEY_LEN..],
        server_public_bytes.as_slice()
    );

    let props = parse_properties(&init_plain[128..]).expect("metadata");
    let socket_type = props
        .iter()
        .find(|(name, _)| name == "Socket-Type")
        .map(|(_, value)| String::from_utf8_lossy(value).into_owned())
        .unwrap_or_default();

    // --- READY ----------------------------------------------------------
    let ready_body = build_ready_body(&curve_box, &zmtp_property(b"Socket-Type", b"ROUTER"));
    write_frame_raw(&mut stream, ZMTP_FLAG_COMMAND, &ready_body).await;

    AcceptedCurve {
        stream,
        curve_box,
        cookie_len: cookie.len(),
        socket_type,
        vouch_ok: true,
    }
}

/// Minimal CurveZMQ peer: completes HELLO/WELCOME/INITIATE/READY, then
/// exchanges one multipart message, one PING/PONG pair and one `ping()`.
async fn fake_curve_server(listener: TcpListener, server_private: SecretKey) -> ServerLog {
    let accepted = accept_curve_handshake(&listener, &server_private).await;
    let mut stream = accepted.stream;
    let curve_box = accepted.curve_box;
    let mut log = ServerLog {
        cookie_len: accepted.cookie_len,
        socket_type: accepted.socket_type,
        vouch_ok: accepted.vouch_ok,
        ..ServerLog::default()
    };

    // --- application traffic --------------------------------------------
    let mut received: Vec<Vec<u8>> = Vec::new();
    loop {
        let (flags, body) = read_frame_raw(&mut stream).await;
        assert_eq!(flags & ZMTP_FLAG_COMMAND, 0, "MESSAGE rides a data frame");
        let plain = unseal_server_message(&curve_box, &body, BOX_PREFIX_MSG_CLIENT);
        let inner = plain[0];
        received.push(plain[1..].to_vec());
        if inner & ZMTP_FLAG_MORE == 0 {
            break;
        }
    }
    log.received = received.clone();

    // Sealed PING: the client must answer with a PONG and keep reading.
    let ping_plain = command_plaintext(&build_ping(PING_TTL_DECISEC, b"srv-ctx"));
    assert_eq!(ping_plain[0], ZMTP_FLAG_COMMAND);
    send_message(&mut stream, &curve_box, 1, &ping_plain).await;

    // Echo the multipart message back.
    for (idx, part) in received.iter().enumerate() {
        let mut plain = vec![if idx + 1 == received.len() {
            0u8
        } else {
            ZMTP_FLAG_MORE
        }];
        plain.extend_from_slice(part);
        send_message(&mut stream, &curve_box, (idx + 2) as u64, &plain).await;
    }

    // The client's PONG reply.
    let plain = read_client_message(&mut stream, &curve_box).await;
    assert_eq!(
        plain[0], ZMTP_FLAG_COMMAND,
        "MESSAGE plain must start with the flags octet, not the command length prefix"
    );
    let payload = &plain[1..];
    assert!(payload.starts_with(PONG_NAME));
    log.pongs.push(payload[PONG_NAME.len()..].to_vec());

    // The client's explicit ping().
    let plain = read_client_message(&mut stream, &curve_box).await;
    assert_eq!(
        plain[0], ZMTP_FLAG_COMMAND,
        "MESSAGE plain must start with the flags octet, not the command length prefix"
    );
    let payload = &plain[1..];
    assert!(payload.starts_with(PING_NAME));
    log.ping_ttls.push(u16::from_be_bytes([
        payload[PING_NAME.len()],
        payload[PING_NAME.len() + 1],
    ]));
    log.pings.push(payload[PING_NAME.len() + 2..].to_vec());

    // A final single frame the client reads after its own ping().
    let mut final_plain = vec![0u8];
    final_plain.extend_from_slice(b"gamma");
    send_message(&mut stream, &curve_box, 9, &final_plain).await;

    log
}

// -- integration / transport tests ---------------------------------------

#[tokio::test]
async fn curve_dealer_full_handshake_and_echo() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");

    let mut server_rng = OsRng;
    let server_private = SecretKey::generate(&mut server_rng);
    let server_seed_z85 = z85_encode(&key_bytes(server_private.public_key().as_bytes()));
    assert_eq!(server_seed_z85.len(), 40);
    assert_eq!(
        z85_decode(&server_seed_z85).expect("decode").len(),
        CURVE_KEY_LEN
    );

    let server_task = tokio::spawn(fake_curve_server(listener, server_private));

    let mut dealer = CurveDealer::connect(addr, &server_seed_z85, Duration::from_secs(10))
        .await
        .expect("curve handshake");

    assert_eq!(dealer.server_socket_type(), Some("ROUTER"));
    assert_eq!(
        dealer.short_nonce, 3,
        "HELLO and INITIATE consume nonces 1 and 2"
    );

    dealer
        .send(&[b"alpha".as_slice(), b"beta".as_slice()])
        .await
        .expect("send");

    // The PING sent by the server before the echo must be invisible here.
    let message = dealer.recv().await.expect("recv");
    assert_eq!(message.len(), 2);
    assert_eq!(message[0], b"alpha");
    assert_eq!(message[1], b"beta");

    dealer.ping().await.expect("ping");
    let message = dealer.recv().await.expect("recv after ping");
    assert_eq!(message, vec![b"gamma".to_vec()]);

    let log = tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .expect("server task timed out")
        .expect("server task panicked");

    assert_eq!(log.cookie_len, COOKIE_LEN);
    assert_eq!(log.socket_type, "DEALER");
    assert!(log.vouch_ok, "VOUCH box must re-confirm C'/S");
    assert_eq!(log.received, vec![b"alpha".to_vec(), b"beta".to_vec()]);
    assert_eq!(log.pongs, vec![b"srv-ctx".to_vec()]);
    assert_eq!(log.ping_ttls, vec![PING_TTL_DECISEC]);
    assert!(log.pings.iter().all(|ctx| ctx.is_empty()));
}

/// A plain ZMTP `PING` command frame arriving outside a
/// MESSAGE box must be answered with a plain `PONG` that echoes the
/// context bytes, and the scrambled stream must keep working afterwards.
#[tokio::test]
async fn plaintext_ping_is_answered_with_pong() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");

    let mut server_rng = OsRng;
    let server_private = SecretKey::generate(&mut server_rng);
    let server_seed_z85 = z85_encode(&key_bytes(server_private.public_key().as_bytes()));

    let server_task = tokio::spawn(async move {
        let AcceptedCurve {
            mut stream,
            curve_box,
            ..
        } = accept_curve_handshake(&listener, &server_private).await;

        // Plaintext PING command frame outside any MESSAGE box:
        // `\x04PING` + TTL (2 bytes) + context.
        let plaintext_ping = build_ping(PING_TTL_DECISEC, b"plain-ctx");
        write_frame_raw(&mut stream, ZMTP_FLAG_COMMAND, &plaintext_ping).await;

        // The client must answer with a plain PONG command frame.
        let (flags, pong_body) = read_frame_raw(&mut stream).await;
        assert_ne!(flags & ZMTP_FLAG_COMMAND, 0, "PONG is a command frame");
        assert!(pong_body.starts_with(PONG_NAME));
        assert_eq!(
            &pong_body[PONG_NAME.len()..],
            b"plain-ctx",
            "PONG must echo the PING context verbatim"
        );

        // The scrambled channel still works: send one echo message.
        let mut plain = vec![0u8];
        plain.extend_from_slice(b"after-ping");
        send_message(&mut stream, &curve_box, 3, &plain).await;
    });

    let mut dealer = CurveDealer::connect(addr, &server_seed_z85, Duration::from_secs(10))
        .await
        .expect("curve handshake");

    // The plain PING is invisible to recv(); only the echo surfaces.
    let message = dealer.recv().await.expect("recv");
    assert_eq!(message, vec![b"after-ping".to_vec()]);

    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .expect("server task timed out")
        .expect("server task panicked");
}

/// The unit's PONG to our `ping()` closes the round-trip sample, in each of
/// the three shapes a peer may use (sealed COMMAND, sealed data flags, plain
/// command frame); the PONGs never reach the application.
#[tokio::test]
async fn pong_in_every_shape_closes_the_ping_sample() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let server_private = SecretKey::generate(&mut OsRng);
    let server_seed_z85 = z85_encode(&key_bytes(server_private.public_key().as_bytes()));

    let server_task = tokio::spawn(async move {
        let AcceptedCurve {
            mut stream,
            curve_box,
            ..
        } = accept_curve_handshake(&listener, &server_private).await;
        let mut nonce = 1u64;
        for shape in 0..3 {
            let plain = read_client_message(&mut stream, &curve_box).await;
            assert!(plain[1..].starts_with(PING_NAME));
            match shape {
                0 => {
                    let p = command_plaintext(&build_pong(b""));
                    send_message(&mut stream, &curve_box, nonce, &p).await;
                }
                1 => {
                    let mut p = vec![0u8];
                    p.extend_from_slice(&build_pong(b""));
                    send_message(&mut stream, &curve_box, nonce, &p).await;
                }
                _ => write_frame_raw(&mut stream, ZMTP_FLAG_COMMAND, &build_pong(b"")).await,
            }
            nonce += 1;
            let mut data = vec![0u8];
            data.extend_from_slice(format!("data{shape}").as_bytes());
            send_message(&mut stream, &curve_box, nonce, &data).await;
            nonce += 1;
        }
    });

    let mut dealer = CurveDealer::connect(addr, &server_seed_z85, Duration::from_secs(10))
        .await
        .expect("curve handshake");
    for shape in 0..3 {
        dealer.ping().await.expect("ping");
        let message = dealer.recv().await.expect("recv");
        assert_eq!(message, vec![format!("data{shape}").into_bytes()]);
    }
    let samples = dealer.take_ping_samples();
    assert_eq!((samples.sent, samples.missed), (3, 0));
    assert_eq!(samples.rtts.len(), 3);
    assert_eq!(dealer.take_ping_samples().rtts.len(), 0);

    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .expect("server task timed out")
        .expect("server task panicked");
}

#[tokio::test]
async fn connect_rejects_garbage_server_key() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");

    let result = CurveDealer::connect(addr, "not-a-z85-key", Duration::from_secs(5)).await;
    let err = match result {
        Err(e) => e,
        Ok(dealer) => panic!("garbage server key must fail, got {dealer:?}"),
    };
    assert!(matches!(err, CurveError::Seal(_)), "got {err:?}");
    drop(listener);
}

/// Sealed `MESSAGE` box carrying `msg_flags = 0x04` + `\x04PING\x00\x32`
/// must be answered with an scrambled `MESSAGE` box carrying `msg_flags =
/// 0x04` + `\x04PONG` (context echoed) and must NEVER leak to `recv()`.
#[tokio::test]
async fn sealed_ping_gets_sealed_pong_and_no_leak() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");

    let mut server_rng = OsRng;
    let server_private = SecretKey::generate(&mut server_rng);
    let server_seed_z85 = z85_encode(&key_bytes(server_private.public_key().as_bytes()));

    let server_task = tokio::spawn(async move {
        let AcceptedCurve {
            mut stream,
            curve_box,
            ..
        } = accept_curve_handshake(&listener, &server_private).await;

        // Sealed PING: msg_flags = 0x04 + `\x04PING` + TTL 0x0032.
        let ping_plain = command_plaintext(&[0x04, b'P', b'I', b'N', b'G', 0x00, 0x32]);
        send_message(&mut stream, &curve_box, 7, &ping_plain).await;

        // The client must answer with an scrambled MESSAGE box whose
        // plain is msg_flags = 0x04 + `\x04PONG`.
        let plain = read_client_message(&mut stream, &curve_box).await;
        assert_eq!(plain[0], ZMTP_FLAG_COMMAND, "PONG plain flags");
        assert!(plain[1..].starts_with(PONG_NAME), "PONG name");

        // Only after the PING is swallowed can an app message surface.
        let mut final_plain = vec![0u8];
        final_plain.extend_from_slice(b"app-after-ping");
        send_message(&mut stream, &curve_box, 8, &final_plain).await;
    });

    let mut dealer = CurveDealer::connect(addr, &server_seed_z85, Duration::from_secs(10))
        .await
        .expect("curve handshake");

    // The scrambled PING never leaks: recv() returns only the app frame.
    let message = dealer.recv().await.expect("recv");
    assert_eq!(message, vec![b"app-after-ping".to_vec()]);

    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .expect("server task timed out")
        .expect("server task panicked");
}

/// FW 4.1.19 wraps its ZMTP heartbeats in MESSAGE boxes but sets the
/// *data* flags octet (`0x00`) instead of COMMAND (`0x04`). Both PING and
/// PONG in this shape must be handled/swallowed and NEVER leak to `recv()`.
#[tokio::test]
async fn data_flagged_sealed_ping_is_swallowed() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");

    let mut server_rng = OsRng;
    let server_private = SecretKey::generate(&mut server_rng);
    let server_seed_z85 = z85_encode(&key_bytes(server_private.public_key().as_bytes()));

    let server_task = tokio::spawn(async move {
        let AcceptedCurve {
            mut stream,
            curve_box,
            ..
        } = accept_curve_handshake(&listener, &server_private).await;

        // Data-flagged PING: msg_flags = 0x00 + `\x04PING` + TTL 0x0032.
        let ping_plain = [0u8, 0x04, b'P', b'I', b'N', b'G', 0x00, 0x32];
        send_message(&mut stream, &curve_box, 7, &ping_plain).await;

        // The client must answer with an scrambled MESSAGE box whose
        // plain is msg_flags = 0x04 + `\x04PONG`.
        let plain = read_client_message(&mut stream, &curve_box).await;
        assert_eq!(plain[0], ZMTP_FLAG_COMMAND, "PONG plain flags");
        assert!(plain[1..].starts_with(PONG_NAME), "PONG name");

        // Data-flagged PONG: msg_flags = 0x00 + `\x04PONG` must also be
        // swallowed silently without leaking to the caller.
        let pong_plain = [0u8, 0x04, b'P', b'O', b'N', b'G'];
        send_message(&mut stream, &curve_box, 8, &pong_plain).await;

        // Only after both heartbeats are swallowed can an app message surface.
        let mut final_plain = vec![0u8];
        final_plain.extend_from_slice(b"app-after-data-ping");
        send_message(&mut stream, &curve_box, 9, &final_plain).await;
    });

    let mut dealer = CurveDealer::connect(addr, &server_seed_z85, Duration::from_secs(10))
        .await
        .expect("curve handshake");

    // Neither data-flagged heartbeat leaks: recv() returns only the app frame.
    let message = dealer.recv().await.expect("recv");
    assert_eq!(message, vec![b"app-after-data-ping".to_vec()]);

    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .expect("server task timed out")
        .expect("server task panicked");
}

// -- GAP-13: socket options + case-insensitive READY ---------------------

/// A peer may advertise the metadata key as `socket-type` / `SOCKET-TYPE`
/// instead of `Socket-Type`; the READY lookup must match case-insensitively.
#[tokio::test]
async fn ready_socket_type_matches_case_insensitively() {
    let (_s_secret, s_public, _) = generate_keypair().expect("server keypair");
    let (c_private, _c_public, _) = generate_keypair().expect("client keypair");
    let curve_box = SalsaBox::new(&s_public, &c_private);

    for name in ["socket-type", "SOCKET-TYPE", "Socket-Type"] {
        let mut plain = zmtp_property(name.as_bytes(), b"ROUTER");
        plain.extend_from_slice(&zmtp_property(b"Identity", b""));
        let props =
            parse_ready(&build_ready_body(&curve_box, &plain), &curve_box).expect("READY parse");
        let found = props
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("Socket-Type"))
            .map(|(_, value)| value.clone());
        assert_eq!(
            found.as_deref(),
            Some(b"ROUTER".as_slice()),
            "READY property {name:?} must match case-insensitively"
        );
    }
}

/// `connect_with_keys` must enable `TCP_NODELAY` on the connected socket.
#[tokio::test]
async fn connect_with_keys_sets_tcp_nodelay() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");

    let mut server_rng = OsRng;
    let server_private = SecretKey::generate(&mut server_rng);
    let server_seed_z85 = z85_encode(&key_bytes(server_private.public_key().as_bytes()));

    let server_task = tokio::spawn(fake_curve_server(listener, server_private));

    let keys = generate_curve_client_pair().expect("client keys");
    let mut dealer =
        CurveDealer::connect_with_keys(addr, &server_seed_z85, Duration::from_secs(10), keys)
            .await
            .expect("curve handshake");

    assert!(
        dealer.zmtp.stream.nodelay().expect("nodelay"),
        "connect_with_keys must enable TCP_NODELAY"
    );

    // Run the scripted exchange so the fake server task can finish.
    dealer
        .send(&[b"nodelay-probe".as_slice()])
        .await
        .expect("send");
    let message = dealer.recv().await.expect("recv");
    assert_eq!(message, vec![b"nodelay-probe".to_vec()]);
    dealer.ping().await.expect("ping");
    let message = dealer.recv().await.expect("recv after ping");
    assert_eq!(message, vec![b"gamma".to_vec()]);

    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .expect("server task timed out")
        .expect("server task panicked");
}

// -- cancellation safety & nonce integrity -------------------------------

/// Cancelling `CurveDealer::recv()` between multipart frames (after `MORE=1`
/// has already been unscrambled) must retain the buffered parts so the next
/// `recv()` returns the complete multipart message intact.
#[tokio::test]
async fn multipart_recv_is_cancellation_safe() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");

    let mut server_rng = OsRng;
    let server_private = SecretKey::generate(&mut server_rng);
    let server_seed_z85 = z85_encode(&key_bytes(server_private.public_key().as_bytes()));
    let gate = Arc::new(Notify::new());
    let server_gate = Arc::clone(&gate);

    let server_task = tokio::spawn(async move {
        let AcceptedCurve {
            mut stream,
            curve_box,
            ..
        } = accept_curve_handshake(&listener, &server_private).await;

        // Send frame 0 with MORE=1, then pause until client cancels recv().
        let mut part0 = vec![ZMTP_FLAG_MORE];
        part0.extend_from_slice(b"part-one");
        send_message(&mut stream, &curve_box, 1, &part0).await;

        server_gate.notified().await;

        // Send frame 1 with MORE=0 (completing the multipart message).
        let mut part1 = vec![0u8];
        part1.extend_from_slice(b"part-two");
        send_message(&mut stream, &curve_box, 2, &part1).await;
    });

    let mut dealer = CurveDealer::connect(addr, &server_seed_z85, Duration::from_secs(10))
        .await
        .expect("curve handshake");

    // Cancel recv() after frame 0 has been read and unscrambled.
    let timed_out = tokio::time::timeout(Duration::from_millis(100), dealer.recv()).await;
    assert!(
        timed_out.is_err(),
        "recv must time out while waiting for part 2"
    );
    assert_eq!(
        dealer.last_server_nonce, 1,
        "part 1 must have been unscrambled and buffered before cancellation"
    );

    // Release part 2 and verify both parts are delivered together.
    gate.notify_one();
    let message = dealer.recv().await.expect("resumed recv");
    assert_eq!(message, vec![b"part-one".to_vec(), b"part-two".to_vec()]);

    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .expect("server task timed out")
        .expect("server task panicked");
}

/// A tampered MESSAGE frame claiming a high nonce must fail seal verification
/// WITHOUT advancing `last_server_nonce`, so legitimate subsequent messages
/// with the expected next nonce still succeed.
#[tokio::test]
async fn tampered_payload_does_not_advance_server_nonce() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");

    let mut server_rng = OsRng;
    let server_private = SecretKey::generate(&mut server_rng);
    let server_seed_z85 = z85_encode(&key_bytes(server_private.public_key().as_bytes()));

    let server_task = tokio::spawn(async move {
        let AcceptedCurve {
            mut stream,
            curve_box,
            ..
        } = accept_curve_handshake(&listener, &server_private).await;

        // Valid message at nonce 1.
        let mut msg1 = vec![0u8];
        msg1.extend_from_slice(b"first");
        send_message(&mut stream, &curve_box, 1, &msg1).await;

        // Tampered MESSAGE claiming nonce 100 (corrupted tag/scrambled data).
        let mut bad_sealed = curve_box
            .encrypt(
                &box_nonce(BOX_PREFIX_MSG_SERVER, &100u64.to_be_bytes()).expect("nonce"),
                b"\x00forged".as_slice(),
            )
            .expect("scramble");
        bad_sealed[0] ^= 0xFF;
        let mut bad_body =
            Vec::with_capacity(MESSAGE_NAME.len() + SHORT_NONCE_LEN + bad_sealed.len());
        bad_body.extend_from_slice(MESSAGE_NAME);
        bad_body.extend_from_slice(&100u64.to_be_bytes());
        bad_body.extend_from_slice(&bad_sealed);
        write_frame_raw(&mut stream, 0, &bad_body).await;

        // Legitimate message at nonce 2: must still be accepted because nonce
        // 100 failed handshakes and must not have advanced the watermark.
        let mut msg2 = vec![0u8];
        msg2.extend_from_slice(b"second");
        send_message(&mut stream, &curve_box, 2, &msg2).await;
    });

    let mut dealer = CurveDealer::connect(addr, &server_seed_z85, Duration::from_secs(10))
        .await
        .expect("curve handshake");

    let first = dealer.recv().await.expect("first valid recv");
    assert_eq!(first, vec![b"first".to_vec()]);
    assert_eq!(dealer.last_server_nonce, 1);

    let err = dealer.recv().await.expect_err("tampered frame must fail");
    assert!(matches!(err, CurveError::Seal(_)), "got {err:?}");
    assert_eq!(
        dealer.last_server_nonce, 1,
        "failed unseal must not advance last_server_nonce"
    );

    let second = dealer
        .recv()
        .await
        .expect("subsequent valid message at nonce 2 must succeed");
    assert_eq!(second, vec![b"second".to_vec()]);
    assert_eq!(dealer.last_server_nonce, 2);

    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .expect("server task timed out")
        .expect("server task panicked");
}

/// Handshake must abort instead of livelocking if a peer floods unexpected
/// non-matching frames before `WELCOME`.
#[tokio::test]
async fn handshake_caps_unexpected_frames() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");

    let mut server_rng = OsRng;
    let server_private = SecretKey::generate(&mut server_rng);
    let server_seed_z85 = z85_encode(&key_bytes(server_private.public_key().as_bytes()));

    let server_task = tokio::spawn(async move {
        let (mut stream, _peer) = listener.accept().await.expect("accept");
        let _ = read_n(&mut stream, ZMTP_GREETING_LEN).await;
        stream.write_all(&build_greeting()).await.expect("greeting");
        let _ = read_frame_raw(&mut stream).await; // HELLO
        for _ in 0..10 {
            let _ = stream
                .write_all(&encode_frame(ZMTP_FLAG_COMMAND, b"\x04JUNK"))
                .await;
        }
    });

    let err = CurveDealer::connect(addr, &server_seed_z85, Duration::from_secs(5))
        .await
        .expect_err("junk flood must fail handshake");
    assert!(matches!(err, CurveError::Protocol(_)), "got {err:?}");

    let _ = tokio::time::timeout(Duration::from_secs(5), server_task).await;
}

/// A multipart message with more than `MAX_MULTIPART_FRAMES` (64) frames must
/// be rejected instead of growing the buffer without bound.
#[tokio::test]
async fn multipart_frame_cap_rejects_runaway_message() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");

    let mut server_rng = OsRng;
    let server_private = SecretKey::generate(&mut server_rng);
    let server_seed_z85 = z85_encode(&key_bytes(server_private.public_key().as_bytes()));

    let server_task = tokio::spawn(async move {
        let AcceptedCurve {
            mut stream,
            curve_box,
            ..
        } = accept_curve_handshake(&listener, &server_private).await;
        // 65 frames, every one flagged MORE: the cap trips on the 65th.
        for nonce in 1..=65u64 {
            let mut part = vec![ZMTP_FLAG_MORE];
            part.extend_from_slice(b"runaway-part");
            send_message(&mut stream, &curve_box, nonce, &part).await;
        }
        // Hold the connection open briefly so the client can process the cap.
        tokio::time::sleep(Duration::from_millis(250)).await;
    });

    let mut dealer = CurveDealer::connect(addr, &server_seed_z85, Duration::from_secs(10))
        .await
        .expect("curve handshake");
    let err = dealer
        .recv()
        .await
        .expect_err("multipart frame cap must reject the message");
    assert!(matches!(err, CurveError::Protocol(_)), "got {err:?}");

    server_task.abort();
}

/// A multipart message whose accumulated payload exceeds
/// `MAX_MULTIPART_BYTES` (4 MiB) must be rejected even while staying under the
/// 64-frame cap.
#[tokio::test]
async fn multipart_byte_cap_rejects_runaway_message() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");

    let mut server_rng = OsRng;
    let server_private = SecretKey::generate(&mut server_rng);
    let server_seed_z85 = z85_encode(&key_bytes(server_private.public_key().as_bytes()));

    let server_task = tokio::spawn(async move {
        let AcceptedCurve {
            mut stream,
            curve_box,
            ..
        } = accept_curve_handshake(&listener, &server_private).await;
        // 62 frames x 70 000 bytes = 4.34 MB > 4 MiB, still under 64 frames.
        for nonce in 1..=62u64 {
            let mut part = vec![ZMTP_FLAG_MORE];
            part.extend_from_slice(&vec![0xABu8; 70_000]);
            send_message(&mut stream, &curve_box, nonce, &part).await;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    });

    let mut dealer = CurveDealer::connect(addr, &server_seed_z85, Duration::from_secs(10))
        .await
        .expect("curve handshake");
    let err = dealer
        .recv()
        .await
        .expect_err("multipart byte cap must reject the message");
    assert!(matches!(err, CurveError::Protocol(_)), "got {err:?}");

    server_task.abort();
}
