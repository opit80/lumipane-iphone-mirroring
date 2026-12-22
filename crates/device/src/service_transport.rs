//! Interrupt the transport even while jktcp is inside its SYN-ACK wait.

use std::{
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
};

use idevice::ReadWrite;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

#[derive(Debug)]
struct State {
    stream: Option<Box<dyn ReadWrite>>,
    reader: Option<Waker>,
    writer: Option<Waker>,
    media: bool,
    failure_logged: bool,
}

#[derive(Debug)]
struct Transport(Arc<Mutex<State>>);

pub(crate) struct TransportGuard {
    state: Arc<Mutex<State>>,
    _usb: Option<crate::conn::UsbTunnelPermit>,
}

pub(crate) fn interruptible(stream: Box<dyn ReadWrite>) -> (Box<dyn ReadWrite>, TransportGuard) {
    let state = Arc::new(Mutex::new(State {
        stream: Some(stream), reader: None, writer: None, media: false, failure_logged: false,
    }));
    (Box::new(Transport(state.clone())), TransportGuard { state, _usb: None })
}

impl TransportGuard {
    pub(crate) fn hold_usb(&mut self, permit: crate::conn::UsbTunnelPermit) { self._usb = Some(permit); }
    pub(crate) fn monitor_media(&self) { self.state.lock().unwrap().media = true; }
}

impl State {
    fn failed(&mut self, operation: &'static str, reason: &str) {
        if self.media && !self.failure_logged {
            self.failure_logged = true;
            tracing::warn!(operation, reason, "video tunnel transport failed; adapter closure will end the media session");
        }
    }
}

impl Drop for TransportGuard {
    fn drop(&mut self) {
        let (stream, reader, writer) = {
            let mut state = self.state.lock().unwrap();
            (state.stream.take(), state.reader.take(), state.writer.take())
        };
        drop(stream);
        if let Some(waker) = reader { waker.wake(); }
        if let Some(waker) = writer { waker.wake(); }
    }
}

fn closed() -> io::Error { io::Error::new(io::ErrorKind::ConnectionAborted, "device services transport cancelled") }

impl AsyncRead for Transport {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let mut state = self.0.lock().unwrap();
        state.reader = Some(cx.waker().clone());
        let filled = buf.filled().len();
        let has_room = buf.remaining() > 0;
        let result = match state.stream.as_mut() {
            Some(stream) => Pin::new(stream).poll_read(cx, buf),
            None => Poll::Ready(Err(closed())),
        };
        if state.stream.is_some() {
            match &result {
                Poll::Ready(Err(error)) => state.failed("read", &error.to_string()),
                Poll::Ready(Ok(())) if has_room && buf.filled().len() == filled => {
                    state.failed("read", "remote tunnel socket reached EOF (device or transport disconnected)");
                }
                _ => {}
            }
        }
        result
    }
}

impl AsyncWrite for Transport {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let mut state = self.0.lock().unwrap();
        state.writer = Some(cx.waker().clone());
        let result = match state.stream.as_mut() {
            Some(stream) => Pin::new(stream).poll_write(cx, buf),
            None => Poll::Ready(Err(closed())),
        };
        if state.stream.is_some() && let Poll::Ready(Err(error)) = &result {
            state.failed("write", &error.to_string());
        }
        result
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut state = self.0.lock().unwrap();
        state.writer = Some(cx.waker().clone());
        match state.stream.as_mut() {
            Some(stream) => Pin::new(stream).poll_flush(cx),
            None => Poll::Ready(Err(closed())),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut state = self.0.lock().unwrap();
        state.writer = Some(cx.waker().clone());
        match state.stream.as_mut() {
            Some(stream) => Pin::new(stream).poll_shutdown(cx),
            None => Poll::Ready(Err(closed())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn media_eof_records_transport_failure_without_changing_read_result() {
        let (stream, peer) = tokio::io::duplex(16);
        let (mut stream, guard) = interruptible(Box::new(stream));
        guard.monitor_media();
        drop(peer);
        assert_eq!(stream.read(&mut [0; 1]).await.unwrap(), 0);
        assert!(guard.state.lock().unwrap().failure_logged);
        assert_eq!(stream.read(&mut [0; 1]).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn media_write_failure_records_transport_cause() {
        let (stream, peer) = tokio::io::duplex(16);
        let (mut stream, guard) = interruptible(Box::new(stream));
        guard.monitor_media();
        drop(peer);
        assert_eq!(stream.write_all(b"packet").await.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        assert!(guard.state.lock().unwrap().failure_logged);
    }

    #[tokio::test]
    async fn cancellation_wakes_blocked_read_and_closes_socket() {
        let (stream, mut peer) = tokio::io::duplex(16);
        let (mut stream, guard) = interruptible(Box::new(stream));
        let task = tokio::spawn(async move { stream.read_u8().await });
        tokio::task::yield_now().await;
        drop(guard);
        let error = tokio::time::timeout(std::time::Duration::from_secs(1), task).await.unwrap().unwrap().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
        assert_eq!(peer.read(&mut [0; 1]).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn cancellation_wakes_blocked_write() {
        let (stream, _peer) = tokio::io::duplex(1);
        let (mut stream, guard) = interruptible(Box::new(stream));
        let task = tokio::spawn(async move { stream.write_all(&[0; 2]).await });
        tokio::task::yield_now().await;
        drop(guard);
        let error = tokio::time::timeout(std::time::Duration::from_secs(1), task).await.unwrap().unwrap().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
    }

    #[tokio::test]
    async fn cancellation_interrupts_jktcp_syn_wait() {
        let (stream, mut peer) = tokio::io::duplex(4096);
        let (stream, guard) = interruptible(Box::new(stream));
        let mut adapter = idevice::tcp::adapter::Adapter::new(
            Box::new(stream), "fd00::1".parse().unwrap(), "fd00::2".parse().unwrap(),
        ).to_async_handle();
        let task = tokio::spawn(async move { adapter.connect(12345).await });
        let mut syn = [0; 60];
        tokio::time::timeout(std::time::Duration::from_secs(1), peer.read_exact(&mut syn)).await.unwrap().unwrap();
        assert!(!task.is_finished());
        drop(guard);
        let result = tokio::time::timeout(std::time::Duration::from_secs(1), task).await.unwrap().unwrap();
        assert!(result.is_err(), "the background SYN wait survived transport cancellation");
        // The SYN can include TCP options beyond the fixed header read above.
        tokio::time::timeout(std::time::Duration::from_secs(1), peer.read_to_end(&mut Vec::new())).await.unwrap().unwrap();
    }
}
