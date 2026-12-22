//! Keep CDTunnel packets intact when jktcp cancels an ACK's write_all in
//! AdapterHandle's select! (for example when HID/RTCP work becomes ready).
//! A poll_write accepts the entire packet or nothing. Only the writer task
//! touches the physical write half; cancellation never abandons a packet prefix.
//! The surrounding TransportGuard still closes the physical socket immediately.

use std::{
    collections::VecDeque,
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
    time::Duration,
};

use idevice::ReadWrite;
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf, ReadHalf, WriteHalf},
    sync::Notify,
};

const CAPACITY: usize = 256 * 1024;
const MAX_PACKET: usize = 40 + u16::MAX as usize;
const SLOW_WRITE: Duration = Duration::from_millis(50);
const WRITE_LIMIT: Duration = Duration::from_secs(2);

#[derive(Default)]
struct State {
    queue: VecDeque<Vec<u8>>,
    // Includes the packet currently being written.
    bytes: usize,
    error: Option<(io::ErrorKind, String)>,
    reader: Option<Waker>,
    writer: Option<Waker>,
}

impl State {
    fn error(&self) -> io::Result<()> {
        match &self.error {
            Some((kind, message)) => Err(io::Error::new(*kind, message.clone())),
            None => Ok(()),
        }
    }
}

struct PacketIo {
    read: ReadHalf<Box<dyn ReadWrite>>,
    state: Arc<Mutex<State>>,
    ready: Arc<Notify>,
    task: tokio::task::AbortHandle,
}

impl std::fmt::Debug for PacketIo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CDTunnel packet writer")
    }
}

pub(in crate::conn) fn wrap(stream: Box<dyn ReadWrite>) -> Box<dyn ReadWrite> {
    let (read, write) = tokio::io::split(stream);
    let state = Arc::new(Mutex::new(State::default()));
    let ready = Arc::new(Notify::new());
    let task = tokio::spawn(writer(write, state.clone(), ready.clone()));
    Box::new(PacketIo {
        read,
        state,
        ready,
        task: task.abort_handle(),
    })
}

async fn writer(
    mut write: WriteHalf<Box<dyn ReadWrite>>,
    state: Arc<Mutex<State>>,
    ready: Arc<Notify>,
) {
    loop {
        let packet = state.lock().unwrap().queue.pop_front();
        let Some(packet) = packet else {
            ready.notified().await;
            continue;
        };
        let send = async {
            let mut sent = 0;
            while sent < packet.len() {
                let count = write.write(&packet[sent..]).await?;
                if count == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "USB tunnel write returned zero",
                    ));
                }
                sent += count;
                if sent < packet.len() {
                    tracing::debug!(
                        packet_bytes = packet.len(),
                        written_bytes = sent,
                        "USB tunnel short write; packet tail retained across adapter cancellation"
                    );
                }
            }
            write.flush().await
        };
        tokio::pin!(send);
        let started = std::time::Instant::now();
        let result = tokio::select! {
            result = &mut send => result,
            _ = tokio::time::sleep(SLOW_WRITE) => {
                tracing::warn!(packet_bytes = packet.len(), queued_bytes = state.lock().unwrap().bytes,
                    "USB tunnel write stalled for 50 ms; HID and RTCP share this transport");
                tokio::time::timeout(WRITE_LIMIT - SLOW_WRITE, &mut send).await
                    .unwrap_or_else(|_| Err(io::Error::new(io::ErrorKind::TimedOut, "USB tunnel write stalled for 2 s")))
            }
        };
        let (reader, writer) = {
            let mut state = state.lock().unwrap();
            state.bytes -= packet.len();
            if let Err(error) = &result {
                tracing::warn!(elapsed_ms = started.elapsed().as_millis() as u64, %error,
                    "USB tunnel writer failed; discarding transport, not reusing partial packet");
                state.error = Some((error.kind(), error.to_string()));
                state.queue.clear();
                state.bytes = 0;
            }
            (state.reader.take(), state.writer.take())
        };
        if let Some(waker) = reader {
            waker.wake();
        }
        if let Some(waker) = writer {
            waker.wake();
        }
        if result.is_err() {
            return;
        }
    }
}

impl AsyncRead for PacketIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        {
            let mut state = self.state.lock().unwrap();
            state.error()?;
            state.reader = Some(cx.waker().clone());
        }
        Pin::new(&mut self.read).poll_read(cx, buf)
    }
}

impl AsyncWrite for PacketIo {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut state = self.state.lock().unwrap();
        state.error()?;
        if buf.len() > MAX_PACKET {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "oversized CDTunnel packet",
            )));
        }
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        if state.bytes + buf.len() > CAPACITY {
            state.writer = Some(cx.waker().clone());
            return Poll::Pending;
        }
        state.bytes += buf.len();
        state.queue.push_back(buf.to_vec());
        self.ready.notify_one();
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut state = self.state.lock().unwrap();
        state.error()?;
        if state.bytes == 0 {
            return Poll::Ready(Ok(()));
        }
        state.writer = Some(cx.waker().clone());
        Poll::Pending
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_flush(cx)
    }
}

impl Drop for PacketIo {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
#[path = "packet_io_tests.rs"]
mod tests;
