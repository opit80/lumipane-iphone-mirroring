use super::*;
use std::{sync::atomic::AtomicUsize, thread};

fn packet(seq: u16) -> AudioPacket {
    AudioPacket {
        seq,
        rtp_ts: seq as u32 * FRAME as u32,
        arrival_us: 123,
        data: vec![seq as u8],
    }
}

#[test]
fn idle_and_disconnected_audio_never_open_decoder_or_output() {
    let (tx, rx) = mpsc::sync_channel(256);
    let (waiting_tx, waiting_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let opened = Arc::new(AtomicUsize::new(0));
    let opens = opened.clone();
    let worker = thread::spawn(move || {
        waiting_tx.send(()).unwrap();
        let result = open_on_packet(&rx, || {
            opens.fetch_add(1, Relaxed);
            Ok(())
        });
        done_tx.send(result.unwrap().is_none()).unwrap();
    });
    waiting_rx.recv().unwrap();
    assert_eq!(
        done_rx.recv_timeout(Duration::from_millis(100)),
        Err(mpsc::RecvTimeoutError::Timeout),
        "worker must wait for audio or sender disconnect"
    );
    assert_eq!(opened.load(Relaxed), 0);
    drop(tx);
    assert!(done_rx.recv_timeout(Duration::from_secs(2)).unwrap());
    worker.join().unwrap();
    assert_eq!(opened.load(Relaxed), 0);
}

#[test]
fn lazy_open_preserves_first_packet_and_buffered_recording_order() {
    let (tx, rx) = mpsc::sync_channel(256);
    let out = AudioOut {
        tx,
        state: Arc::default(),
    };
    out.set_muted(true);
    let recording = out.record();
    out.push(7, 3360, 123, &[7]);
    let opened = AtomicUsize::new(0);
    let (first, ()) = open_on_packet(&rx, || {
        opened.fetch_add(1, Relaxed);
        // Packets may arrive during AAC/CPAL startup; they must follow the
        // triggering packet and reach the independent recording feed too.
        out.push(8, 3840, 124, &[8]);
        out.push(9, 4320, 125, &[9]);
        Ok(())
    })
    .unwrap()
    .unwrap();
    assert_eq!(opened.load(Relaxed), 1);
    assert_eq!(first.rtp_ts, 3360);
    assert_eq!(first.arrival_us, 123);
    assert_eq!(first.data, [7]);
    let playback: Vec<_> = std::iter::once(first)
        .chain(rx.try_iter())
        .map(|p| p.seq)
        .collect();
    assert_eq!(playback, [7, 8, 9]);
    assert_eq!(
        recording.rx.try_iter().map(|p| p.seq).collect::<Vec<_>>(),
        playback
    );
    assert!(out.is_muted());
}

#[test]
fn output_open_failure_is_reported_after_first_packet() {
    let (tx, rx) = mpsc::sync_channel(1);
    tx.send(packet(1)).unwrap();
    let error = open_on_packet::<()>(&rx, || anyhow::bail!("output unavailable")).unwrap_err();
    assert_eq!(error.to_string(), "output unavailable");
    assert!(rx.try_recv().is_err());
}
