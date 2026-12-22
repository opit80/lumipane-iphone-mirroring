use super::*;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use tokio::io::AsyncWriteExt;

struct VideoProbe(Arc<AtomicU64>);

impl MediaSink for VideoProbe {
    fn session_started(&mut self, _: &DeviceInfo, _: KeyframeRequester) {}
    fn rtp(&mut self, _: u16, _: u32, _: bool, _: &[u8], _: u64) -> bool {
        self.0.fetch_add(1, Relaxed);
        false
    }
    fn session_ended(&mut self) {}
}

#[tokio::test]
async fn blocked_hid_drops_input_while_actual_video_receive_loop_stays_alive() {
    let (tunnel, peer) = crate::conn::tests::fake_media_tunnel();
    let mut phone = idevice::tcp::adapter::Adapter::new(
        Box::new(peer),
        "fd00::2".parse().unwrap(),
        "fd00::1".parse().unwrap(),
    )
    .to_async_handle();
    let video = Arc::new(tunnel.adapter.bind_udp(5000).await.unwrap());
    let sender = phone.bind_udp(6000).await.unwrap();
    let feedback = feedback::spawn(video.clone(), 6001, 1, RctlMode::Off, false);
    let frames = Arc::new(AtomicU64::new(0));
    let (cancel, cancelled) = oneshot::channel();
    let mut media = tokio::spawn(rx_loop(
        VideoProbe(frames.clone()),
        video,
        feedback,
        || 1,
        cancelled,
        Arc::new(AtomicU64::new(0)),
    ));

    let (tx, mut rx) = mpsc::unbounded_channel();
    let (disabled, disabled_rx) = oneshot::channel();
    let mut input = tokio::spawn(async move {
        // Model a HID socket that accepts a prefix, then never drains. The
        // session policy must preserve media on the resulting send error.
        let (mut hid_socket, _silent_phone) = tokio::io::duplex(1);
        let result = tokio::time::timeout(
            Duration::from_millis(20),
            hid_socket.write_all(b"touch report"),
        )
        .await;
        assert!(result.is_err());
        drop(hid_socket);
        let _ = disabled.send(());
        input_ended(Err(anyhow!("HID send timed out")), &mut rx).await
    });
    disabled_rx.await.unwrap();
    for seq in 1..=6u16 {
        tx.send((1, HidEvent::Touch { x: 10, y: 10 })).unwrap();
        let mut rtp = vec![0x80, VIDEO_PT, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0x40];
        rtp[2..4].copy_from_slice(&seq.to_be_bytes());
        sender.send_to(5000, rtp).await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), async {
            while frames.load(Relaxed) < seq as u64 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        tokio::select! {
            _ = &mut input => panic!("failed HID ended the session despite live video"),
            _ = &mut media => panic!("video receiver stopped despite incoming RTP"),
            _ = tokio::time::sleep(Duration::from_millis(5)) => {}
        }
    }
    assert_eq!(frames.load(Relaxed), 6);
    // Only the session owner/media termination cancels the disabled HID task.
    cancel.send(()).unwrap();
    assert_eq!(media.await.unwrap().1, "stopped");
    input.abort();
    assert!(input.await.unwrap_err().is_cancelled());
    phone.close().await.unwrap();
    drop(tunnel);
}

#[test]
fn hid_setup_failure_preserves_media_but_user_cancellation_still_disconnects() {
    assert!(
        input_setup::<()>(Err(anyhow!("HID setup timed out")))
            .unwrap()
            .is_none()
    );
    assert_eq!(input_setup(Ok(42)).unwrap(), Some(42));
    for reason in [USER_DISCONNECT, REQUEST_CHANGED] {
        assert_eq!(
            input_setup::<()>(Err(anyhow!(reason)))
                .unwrap_err()
                .to_string(),
            reason
        );
    }
}
