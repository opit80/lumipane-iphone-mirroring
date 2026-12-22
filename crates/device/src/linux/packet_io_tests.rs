use super::*;
use idevice::tcp::{
    adapter::Adapter,
    packets::{Ipv6Packet, ProtocolNumber, TcpFlags, TcpPacket, UdpPacket},
};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

// Force a short physical write followed by Pending, exactly where a Unix
// socket under backpressure can suspend an ACK's write_all.
#[derive(Debug)]
struct Gate {
    remaining: AtomicUsize,
    blocked: AtomicUsize,
    waker: Mutex<Option<Waker>>,
    changed: Notify,
}

#[derive(Debug)]
struct ShortWrites(DuplexStream, Arc<Gate>);

impl AsyncRead for ShortWrites {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for ShortWrites {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let count = self.1.remaining.load(SeqCst).min(buf.len());
        if count == 0 {
            *self.1.waker.lock().unwrap() = Some(cx.waker().clone());
            self.1.blocked.fetch_add(1, SeqCst);
            self.1.changed.notify_one();
            return Poll::Pending;
        }
        let result = Pin::new(&mut self.0).poll_write(cx, &buf[..count]);
        if let Poll::Ready(Ok(written)) = result {
            self.1.remaining.fetch_sub(written, SeqCst);
        }
        result
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

async fn packet(peer: &mut DuplexStream) -> Vec<u8> {
    let mut bytes = vec![0; 40];
    peer.read_exact(&mut bytes).await.unwrap();
    let len = u16::from_be_bytes([bytes[4], bytes[5]]) as usize;
    bytes.resize(40 + len, 0);
    peer.read_exact(&mut bytes[40..]).await.unwrap();
    bytes
}

async fn interrupted_ack(queued: bool) {
    let host: std::net::Ipv6Addr = "fd00::1".parse().unwrap();
    let phone: std::net::Ipv6Addr = "fd00::2".parse().unwrap();
    let gate = Arc::new(Gate {
        remaining: AtomicUsize::new(usize::MAX),
        blocked: AtomicUsize::new(0),
        waker: Mutex::new(None),
        changed: Notify::new(),
    });
    let (io, mut peer) = tokio::io::duplex(65536);
    let (stream, guard) =
        crate::service_transport::interruptible(Box::new(ShortWrites(io, gate.clone())));
    let stream = if queued { wrap(stream) } else { stream };
    let mut adapter = Adapter::new(Box::new(stream), host.into(), phone.into()).to_async_handle();
    let udp = adapter.bind_udp(5000).await.unwrap();
    let video = adapter.bind_udp(5001).await.unwrap();
    let connecting = tokio::spawn({
        let mut adapter = adapter.clone();
        async move { adapter.connect(12345).await }
    });
    let syn = TcpPacket::parse(&packet(&mut peer).await[40..]).unwrap();
    let inbound = |payload: &[u8], syn_flag: bool| {
        let tcp = TcpPacket::create(
            phone.into(),
            host.into(),
            12345,
            syn.source_port,
            if syn_flag { 100 } else { 101 },
            syn.sequence_number.wrapping_add(1),
            TcpFlags {
                syn: syn_flag,
                ack: true,
                ..Default::default()
            },
            65535,
            &[],
            payload,
        );
        Ipv6Packet::create(phone, host, ProtocolNumber::Tcp, 64, &tcp)
    };
    peer.write_all(&inbound(&[], true)).await.unwrap();
    let _ack = packet(&mut peer).await;
    let _tcp = connecting.await.unwrap().unwrap();
    gate.remaining.store(7, SeqCst);
    peer.write_all(&inbound(b"reply", false)).await.unwrap();
    while gate.blocked.load(SeqCst) == 0 {
        gate.changed.notified().await;
    }
    let send = tokio::spawn(async move { udp.send_to(6000, b"feedback".to_vec()).await });
    let media = UdpPacket::create(phone.into(), host.into(), 6001, 5001, b"video");
    peer.write_all(&Ipv6Packet::create(
        phone,
        host,
        ProtocolNumber::Udp,
        64,
        &media,
    ))
    .await
    .unwrap();
    if queued {
        // ACK is blocked physically, but the adapter can still accept RTCP.
        assert!(send.await.unwrap().is_ok());
        assert_eq!(
            video.recv().await.unwrap().data,
            b"video",
            "blocked physical ACK must not stop media reception"
        );
    } else {
        // The outer select picked SendUdp, dropping process_tcp_packet while
        // its ACK write_all had already written 7 bytes.
        while gate.blocked.load(SeqCst) < 2 {
            gate.changed.notified().await;
        }
        assert!(!send.is_finished());
        assert!(
            tokio::time::timeout(Duration::from_millis(10), video.recv())
                .await
                .is_err(),
            "original adapter stops reading media while the write is blocked"
        );
    }
    gate.remaining.store(usize::MAX, SeqCst);
    if let Some(waker) = gate.waker.lock().unwrap().take() {
        waker.wake();
    }
    let mut wire = vec![0; if queued { 60 + 56 } else { 7 + 56 }];
    peer.read_exact(&mut wire).await.unwrap();
    if queued {
        assert_eq!(wire[6], 6, "first frame must be a complete TCP ACK");
        assert_eq!(
            TcpPacket::parse(&wire[40..60])
                .unwrap()
                .acknowledgment_number,
            106
        );
        assert_eq!(wire[60] >> 4, 6);
        assert_eq!(wire[66], 17, "RTCP must start after the complete ACK");
        assert_eq!(&wire[108..], b"feedback");
    } else {
        assert_eq!(
            wire[7] >> 4,
            6,
            "UDP header overwrote the abandoned ACK tail"
        );
        assert_eq!(&wire[55..], b"feedback");
    }
    adapter.close().await.unwrap();
    drop(guard);
}

#[tokio::test]
async fn reproduces_jktcp_ack_truncation_when_rtcp_cancels_partial_write() {
    tokio::time::timeout(Duration::from_secs(2), interrupted_ack(false))
        .await
        .unwrap();
}

#[tokio::test]
async fn queued_packets_survive_jktcp_select_cancellation_without_truncation() {
    tokio::time::timeout(Duration::from_secs(2), interrupted_ack(true))
        .await
        .unwrap();
}

#[tokio::test]
async fn full_queue_cancellation_accepts_no_prefix_and_flush_preserves_order() {
    let (stream, mut peer) = tokio::io::duplex(1);
    let (stream, guard) = crate::service_transport::interruptible(Box::new(stream));
    let mut stream = wrap(stream);
    let fill = vec![1; MAX_PACKET];
    for _ in 0..3 {
        stream.write_all(&fill).await.unwrap();
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(10), stream.write_all(&fill))
            .await
            .is_err()
    );
    let reader = tokio::spawn(async move {
        let mut bytes = vec![0; 3 * MAX_PACKET + 4];
        peer.read_exact(&mut bytes).await.unwrap();
        bytes
    });
    stream.write_all(b"next").await.unwrap();
    stream.flush().await.unwrap();
    let bytes = reader.await.unwrap();
    assert!(bytes[..3 * MAX_PACKET].iter().all(|b| *b == 1));
    assert_eq!(&bytes[3 * MAX_PACKET..], b"next");
    drop(guard);
}

#[tokio::test]
async fn writer_timeout_wakes_media_reader_and_guard_releases_physical_socket() {
    let (stream, mut peer) = tokio::io::duplex(1);
    let (stream, guard) = crate::service_transport::interruptible(Box::new(stream));
    let mut stream = wrap(stream);
    stream.write_all(b"blocked packet").await.unwrap();
    let error = tokio::time::timeout(WRITE_LIMIT + Duration::from_secs(1), stream.read_u8())
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(
        stream
            .write_all(b"must not follow partial packet")
            .await
            .is_err()
    );
    drop(guard);
    let mut bytes = Vec::new();
    peer.read_to_end(&mut bytes).await.unwrap();
    assert_eq!(bytes, b"b");
}

#[tokio::test]
async fn dropping_guard_closes_pending_writer_and_allows_next_usb_tunnel() {
    let device = "kp1-cancelled-writer-reconnect";
    let permit = crate::conn::UsbTunnelPermit::acquire(device).unwrap();
    let (stream, mut peer) = tokio::io::duplex(1);
    let (stream, mut guard) = crate::service_transport::interruptible(Box::new(stream));
    guard.hold_usb(permit);
    let mut stream = wrap(stream);
    stream.write_all(b"pending packet").await.unwrap();
    tokio::task::yield_now().await;
    assert!(crate::conn::UsbTunnelPermit::acquire(device).is_err());
    drop(guard);
    let _next = crate::conn::UsbTunnelPermit::acquire(device).unwrap();
    tokio::time::timeout(Duration::from_secs(1), peer.read_to_end(&mut Vec::new()))
        .await
        .unwrap()
        .unwrap();
    assert!(stream.read_u8().await.is_err());
}
