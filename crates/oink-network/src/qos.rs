//! Interactive QUIC uses a bounded send queue, fixed congestion window and
//! platform socket priority. Low TCP uses the platform default service class.

use std::sync::Arc;

mod fixed_window;

/// Sender-local policy; peers need not negotiate or upgrade together. This
/// only configures the interactive QUIC endpoint, without Low payloads.
pub(crate) fn interactive_congestion(t: &mut quinn::TransportConfig) {
    t.congestion_controller_factory(Arc::new(fixed_window::FixedWindowConfig));
}

/// datagram 发送缓冲（字节，含 quinn 每条约 32 字节的记账开销）。仅供游戏位移/媒体等
/// Instant 消息使用；桌面 Motion 的排队由 Ordered 容量和输入年龄约束。
pub(crate) const DATAGRAM_SEND_BUFFER: usize = 8 * 1024;

/// 连接的发送窗口（已发出未确认 + 缓冲待发的数据，字节）。quinn 默认 10 MiB。
pub(crate) const SEND_WINDOW: u64 = 2 * 1024 * 1024;

#[cfg(target_os = "macos")]
mod priority;
#[cfg(target_os = "macos")]
pub use priority::{AudioPriority, NetworkPriority};

#[cfg(any(target_os = "macos", test))]
mod datagram;
#[cfg(any(windows, test))]
mod source_hint;
#[cfg(target_os = "macos")]
mod udp;
#[cfg(windows)]
mod windows_udp;

pub(crate) fn udp_send_status() -> crate::UdpSendStatus {
    crate::UdpSendStatus {
        #[cfg(windows)]
        windows_source_hint_resends: source_hint::resends(),
        #[cfg(not(windows))]
        windows_source_hint_resends: 0,
        #[cfg(windows)]
        windows_source_hint_segmented_resends: source_hint::segmented_resends(),
        #[cfg(not(windows))]
        windows_source_hint_segmented_resends: 0,
    }
}

// Quinn logs terminal send errors when its connection driver exits. Carry the
// destination in that existing line, also with QoS disabled. No extra send/log.
#[derive(Debug)]
struct DestinationSocket(Arc<dyn quinn::AsyncUdpSocket>, Option<SendErrors>);

/// Error-only bounded mailbox. Never changes the socket result or sends packets.
#[derive(Debug, Default)]
pub(crate) struct SendFailures {
    pub events: std::collections::VecDeque<(std::time::Instant, std::net::SocketAddr, String)>,
    pub dropped: u64,
}
pub(crate) type SendErrors = Arc<std::sync::Mutex<SendFailures>>;
impl SendFailures {
    fn observe(&mut self, destination: std::net::SocketAddr, error: &std::io::Error) {
        if error.kind() == std::io::ErrorKind::WouldBlock {
            return;
        }
        if self.events.len() == 32 {
            self.events.pop_front();
            self.dropped += 1;
        }
        self.events
            .push_back((std::time::Instant::now(), destination, error.to_string()));
    }
}
#[derive(Debug)]
struct SendError {
    destination: std::net::SocketAddr,
    error: std::io::Error,
}
impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}; destination={}", self.error, self.destination)
    }
}
impl std::error::Error for SendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}
fn send_error(error: std::io::Error, destination: std::net::SocketAddr) -> std::io::Error {
    if error.kind() == std::io::ErrorKind::WouldBlock {
        error
    } else {
        std::io::Error::new(error.kind(), SendError { destination, error })
    }
}
#[cfg(windows)]
const MESSAGE_TOO_LONG: i32 = 10040; // WSAEMSGSIZE
#[cfg(target_os = "macos")]
const MESSAGE_TOO_LONG: i32 = libc::EMSGSIZE;

impl quinn::AsyncUdpSocket for DestinationSocket {
    fn create_io_poller(self: Arc<Self>) -> std::pin::Pin<Box<dyn quinn::UdpPoller>> {
        self.0.clone().create_io_poller()
    }
    fn try_send(&self, transmit: &quinn::udp::Transmit<'_>) -> std::io::Result<()> {
        let result = self.0.try_send(transmit);
        // A 1280-byte IPv4 path carries 1252 UDP bytes. Quinn starts at 1200
        // and probes above that. A local size rejection must look like a lost
        // packet so Quinn can lower the probe size. In particular, a connected
        // manual lookup would otherwise record a terminal error and close.
        // Use the individual datagram size for a segmented transmit. Failure
        // even at QUIC's minimum payload is still terminal for a manual lookup.
        #[cfg(any(windows, target_os = "macos"))]
        if let Err(error) = &result
            && error.raw_os_error() == Some(MESSAGE_TOO_LONG)
            && transmit.segment_size.unwrap_or(transmit.contents.len()) > 1200
        {
            return Ok(());
        }
        result.map_err(|e| {
            if let Some(errors) = &self.1 {
                errors
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .observe(transmit.destination, &e);
            }
            send_error(e, transmit.destination)
        })
    }
    fn poll_recv(
        &self,
        cx: &mut std::task::Context<'_>,
        bufs: &mut [std::io::IoSliceMut<'_>],
        meta: &mut [quinn::udp::RecvMeta],
    ) -> std::task::Poll<std::io::Result<usize>> {
        self.0.poll_recv(cx, bufs, meta)
    }
    fn local_addr(&self) -> std::io::Result<std::net::SocketAddr> {
        self.0.local_addr()
    }
    fn may_fragment(&self) -> bool {
        self.0.may_fragment()
    }
    fn max_transmit_segments(&self) -> usize {
        self.0.max_transmit_segments()
    }
    fn max_receive_segments(&self) -> usize {
        self.0.max_receive_segments()
    }
}

pub(crate) fn observe_udp_socket(
    inner: Arc<dyn quinn::AsyncUdpSocket>,
    errors: SendErrors,
) -> Arc<dyn quinn::AsyncUdpSocket> {
    Arc::new(DestinationSocket(inner, Some(errors)))
}
/// EF protects interactive traffic under TCP bulk load. Unmarked TCP roughly
/// doubled p99; BK protected input but cost 35% single-stream throughput.
/// AP queue mapping is not inferred from DSCP.
/// Verified unprivileged on macOS 14.7.8 / 26.6.2, both directions in IP captures.
/// AP WMM mapping and other routers are NOT proven. On macOS 27.2.1 either VO or EF alone
/// shrank unrelated TCP receive windows even during idle keepalives. Keep the
/// socket BE and request both per message only during input or audio forwarding.
/// Quinn's per-packet TOS contains only ECN and overwrites socket-level DSCP;
/// therefore the Darwin sendmsg adapter combines EF with ECN on marked datagrams.
/// Receive processing, ECN, TLS and the AP input/audio route stay unchanged.
/// Windows documents QoS APIs, not IP_TOS, as the supported marking interface.
/// Windows 11 build 26200 does retain socket TOS/TCLASS on loopback, even with a
/// limited token; that does not establish NIC egress or Quinn per-packet marking.
/// No Windows marking is configured here. Arbitrary QOSSetOutgoingDSCPValue needs
/// Administrators/Network Configuration Operators.
pub(crate) fn wrap_udp_socket_observed(
    socket: std::net::UdpSocket,
    errors: SendErrors,
    #[cfg(target_os = "macos")] priority: Arc<NetworkPriority>,
) -> std::io::Result<Arc<dyn quinn::AsyncUdpSocket>> {
    Ok(Arc::new(DestinationSocket(
        wrap_udp_socket_inner(
            socket,
            #[cfg(target_os = "macos")]
            priority,
        )?,
        Some(errors),
    )))
}
/// Manual lookups must surface native unreachability instead of treating it as
/// packet loss until Quinn's idle timeout. This socket is dedicated/connected;
/// the shared endpoint retains its existing transient-error recovery policy.
pub(crate) fn wrap_probe_socket(
    socket: std::net::UdpSocket,
    #[cfg(target_os = "macos")] priority: Arc<NetworkPriority>,
) -> std::io::Result<Arc<dyn quinn::AsyncUdpSocket>> {
    #[cfg(target_os = "macos")]
    {
        udp::Socket::wrap_mode(socket, priority, true)
    }
    #[cfg(windows)]
    {
        windows_udp::Socket::wrap_mode(socket, true)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        quinn::Runtime::wrap_udp_socket(&quinn::TokioRuntime, socket)
    }
}
fn wrap_udp_socket_inner(
    socket: std::net::UdpSocket,
    #[cfg(target_os = "macos")] priority: Arc<NetworkPriority>,
) -> std::io::Result<Arc<dyn quinn::AsyncUdpSocket>> {
    #[cfg(target_os = "macos")]
    {
        udp::Socket::wrap(socket, priority)
    }
    #[cfg(windows)]
    {
        windows_udp::Socket::wrap(socket)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        quinn::Runtime::wrap_udp_socket(&quinn::TokioRuntime, socket)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_udp_error_has_destination_and_would_block_is_unchanged() {
        let destination = "127.0.0.1:47470".parse().unwrap();
        let error = send_error(std::io::Error::other("No route to host"), destination);
        assert_eq!(error.kind(), std::io::ErrorKind::Other);
        assert!(
            error
                .to_string()
                .contains("No route to host; destination=127.0.0.1:47470")
        );
        let error = send_error(
            std::io::Error::new(std::io::ErrorKind::WouldBlock, "would block"),
            destination,
        );
        assert_eq!(error.to_string(), "would block");
    }
}

#[cfg(test)]
mod send_failure_tests {
    use super::*;
    #[derive(Debug)]
    struct FailingSend(fn() -> std::io::Error);
    impl quinn::AsyncUdpSocket for FailingSend {
        fn create_io_poller(self: Arc<Self>) -> std::pin::Pin<Box<dyn quinn::UdpPoller>> {
            unreachable!("send-only fixture")
        }
        fn try_send(&self, _: &quinn::udp::Transmit<'_>) -> std::io::Result<()> {
            Err((self.0)())
        }
        fn poll_recv(
            &self,
            _: &mut std::task::Context<'_>,
            _: &mut [std::io::IoSliceMut<'_>],
            _: &mut [quinn::udp::RecvMeta],
        ) -> std::task::Poll<std::io::Result<usize>> {
            unreachable!("send-only fixture")
        }
        fn local_addr(&self) -> std::io::Result<std::net::SocketAddr> {
            unreachable!("send-only fixture")
        }
    }
    #[test]
    fn observed_socket_preserves_terminal_error_and_records_destination() {
        let failures = SendErrors::default();
        let socket = observe_udp_socket(
            Arc::new(FailingSend(|| std::io::ErrorKind::NetworkUnreachable.into())),
            failures.clone(),
        );
        let destination = "127.0.0.1:47470".parse().unwrap();
        let error = socket
            .try_send(&quinn::udp::Transmit {
                destination,
                contents: b"packet",
                ecn: None,
                segment_size: None,
                src_ip: None,
            })
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NetworkUnreachable);
        assert!(error.to_string().contains(&destination.to_string()));
        let failures = failures.lock().unwrap();
        assert_eq!(failures.events.len(), 1);
        assert_eq!(failures.events[0].1, destination);
        assert_eq!(failures.dropped, 0);
    }
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn size_rejection_at_minimum_udp_payload_is_terminal() {
        let failures = SendErrors::default();
        let socket = observe_udp_socket(
            Arc::new(FailingSend(|| std::io::Error::from_raw_os_error(MESSAGE_TOO_LONG))),
            failures.clone(),
        );
        for segment_size in [None, Some(1200)] {
            let contents = vec![0; if segment_size.is_some() { 2400 } else { 1200 }];
            assert!(
                socket
                    .try_send(&quinn::udp::Transmit {
                        destination: "127.0.0.1:47470".parse().unwrap(),
                        contents: &contents,
                        ecn: None,
                        segment_size,
                        src_ip: None,
                    })
                    .is_err()
            );
        }
        assert_eq!(failures.lock().unwrap().events.len(), 2);
    }
    #[test]
    fn error_observations_are_bounded_and_ignore_would_block() {
        let mut failures = SendFailures::default();
        let destination = "127.0.0.1:47470".parse().unwrap();
        failures.observe(destination, &std::io::ErrorKind::WouldBlock.into());
        assert!(failures.events.is_empty());
        for _ in 0..35 {
            failures.observe(destination, &std::io::ErrorKind::NetworkUnreachable.into());
        }
        assert_eq!(failures.events.len(), 32);
        assert_eq!(failures.dropped, 3);
        assert!(
            failures
                .events
                .iter()
                .all(|(_, address, error)| *address == destination && !error.is_empty())
        );
    }
}
