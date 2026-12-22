//! Diagnose slow HID writes and discard only the HID stream on timeout.

use anyhow::{Context, Result};
use std::{future::Future, time::Duration};

pub(super) async fn send(operation: impl Future<Output = Result<()>>) -> Result<()> {
    tokio::pin!(operation);
    let started = std::time::Instant::now();
    tokio::select! {
        result = &mut operation => result,
        _ = tokio::time::sleep(Duration::from_millis(50)) => {
            tracing::warn!("HID send pending for 50 ms; checking transport/RemoteXPC flow control");
            let result = tokio::time::timeout(Duration::from_millis(1950), &mut operation)
                .await.context("HID send timed out after 2 s; discard the HID streams")?;
            tracing::debug!(elapsed_ms = started.elapsed().as_millis() as u64,
                success = result.is_ok(), "slow HID send finished");
            result
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn stalled_hid_send_is_bounded_and_releases_its_stream() {
        let retained = std::sync::Arc::new(());
        let held = retained.clone();
        let error = send(async move {
            let _held = held;
            std::future::pending().await
        })
        .await
        .unwrap_err();
        assert!(error.to_string().contains("HID send timed out"));
        assert_eq!(std::sync::Arc::strong_count(&retained), 1);
        send(async { Ok(()) }).await.unwrap();
    }
}
