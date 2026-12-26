use super::*;
use crate::{identity::Identity, tls::Credentials};

fn socket(fail_fast: bool) -> Arc<Socket> {
    Arc::new(
        Socket::new(
            std::net::UdpSocket::bind("127.0.0.1:0").unwrap(),
            Arc::default(),
            fail_fast,
        )
        .unwrap(),
    )
}

fn packet(destination: SocketAddr) -> udp::Transmit<'static> {
    udp::Transmit {
        destination,
        ecn: None,
        contents: &[0; 1200],
        segment_size: None,
        src_ip: None,
    }
}

fn blocked() -> io::Result<()> {
    Err(io::Error::from_raw_os_error(libc::EAGAIN))
}

async fn connect(client: &quinn::Endpoint, server: &quinn::Endpoint) -> (quinn::Connection, quinn::Connection) {
    let outbound = client
        .connect(server.local_addr().unwrap(), crate::tls::SERVER_NAME)
        .unwrap();
    tokio::try_join!(outbound, async { server.accept().await.unwrap().await }).unwrap()
}

#[tokio::test]
async fn one_eagain_keeps_existing_and_new_connections_writable() {
    let server_id = Identity::generate();
    let server_tls = Credentials::new(&server_id).unwrap().server_config().unwrap();
    let server_config = quinn::ServerConfig::with_crypto(Arc::new(
        quinn::crypto::rustls::QuicServerConfig::try_from(server_tls).unwrap(),
    ));
    let server = quinn::Endpoint::server(server_config, "127.0.0.1:0".parse().unwrap()).unwrap();
    let io = socket(false);
    let mut client =
        quinn::Endpoint::new_with_abstract_socket(Default::default(), None, io.clone(), Arc::new(quinn::TokioRuntime))
            .unwrap();
    let client_tls = Credentials::new(&Identity::generate())
        .unwrap()
        .client_config(Some(server_id.id()))
        .unwrap();
    client.set_default_client_config(quinn::ClientConfig::new(Arc::new(
        quinn::crypto::rustls::QuicClientConfig::try_from(client_tls).unwrap(),
    )));

    tokio::time::timeout(crate::link::DIAL_BUDGET, async {
        let first = connect(&client, &server).await;
        let second = connect(&client, &server).await;
        // Only replace the syscall. Tokio's shared readiness and all Quinn
        // drivers are real, including the poller created after the error.
        io.try_send_with(&packet(server.local_addr().unwrap()), blocked)
            .unwrap();
        assert!(io.pressure.lock().unwrap().current.is_some());
        for (sender, receiver) in [first, second, connect(&client, &server).await] {
            sender.send_datagram(bytes::Bytes::from_static(b"ping")).unwrap();
            assert_eq!(receiver.read_datagram().await.unwrap().as_ref(), b"ping");
        }
        assert!(io.pressure.lock().unwrap().current.is_none());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn continuous_eagain_is_one_attempt_per_transmit_and_other_errors_stay_distinct() {
    let io = socket(false);
    io.io.writable().await.unwrap();
    let packet = packet(io.local_addr().unwrap());
    let mut calls = 0;
    for _ in 0..1024 {
        io.try_send_with(&packet, || {
            calls += 1;
            blocked()
        })
        .unwrap();
    }
    assert_eq!(calls, 1024);
    for code in [libc::EMSGSIZE, libc::EHOSTUNREACH] {
        io.try_send_with(&packet, || Err(io::Error::from_raw_os_error(code)))
            .unwrap();
    }
    let error = io
        .try_send_with(&packet, || Err(io::Error::from_raw_os_error(libc::EPIPE)))
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    // Dropped MTU probes and route failures are not kernel successes.
    assert_eq!(io.pressure.lock().unwrap().current.as_ref().unwrap().dropped, 1024);
    io.try_send_with(&packet, || Ok(())).unwrap();
    assert!(io.pressure.lock().unwrap().current.is_none());

    let manual = socket(true);
    manual.io.writable().await.unwrap();
    assert_eq!(
        manual.try_send_with(&packet, blocked).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(manual.pressure.lock().unwrap().current.is_none());
}

#[test]
fn rate_limit_pairs_a_reported_failure_with_its_first_success() {
    let mut pressure = Pressure::default();
    let now = Instant::now();
    assert_eq!(pressure.blocked(now, 1200), Some(1200));
    assert!(pressure.blocked(now, 64).is_none());
    let recovered = pressure.recovered().unwrap();
    assert_eq!(
        (recovered.first_bytes, recovered.dropped, recovered.start),
        (1200, 2, now)
    );
    assert!(pressure.recovered().is_none());
    for _ in 0..1000 {
        assert!(pressure.blocked(now + Duration::from_secs(1), 64).is_none());
        assert!(pressure.recovered().is_none());
    }
    assert!(pressure.blocked(now + Duration::from_secs(9), 1200).is_none());
    assert_eq!(pressure.blocked(now + Duration::from_secs(10), 64), Some(1200));
    assert!(pressure.blocked(now + Duration::from_secs(21), 64).is_none());
    assert_eq!(pressure.recovered().unwrap().dropped, 3);
}
