//! One absolute deadline, shared by the outer device-details step and its
//! lockdown phases. Other callers receive a finite eight-second fallback.
use idevice::IdeviceError;
use std::{
    future::Future,
    time::{Duration, Instant},
};
use tokio::time::Instant as Deadline;

tokio::task_local! {
    static BUDGET: Deadline;
}

pub(super) async fn with_budget<T>(limit: Duration, operation: impl Future<Output = T>) -> T {
    let deadline = BUDGET
        .try_with(|deadline| *deadline)
        .map(|parent| parent.min(Deadline::now() + limit))
        .unwrap_or_else(|_| Deadline::now() + limit);
    BUDGET.scope(deadline, operation).await
}

pub(super) fn deadline() -> Deadline {
    BUDGET
        .try_with(|deadline| *deadline)
        .unwrap_or_else(|_| Deadline::now() + Duration::from_secs(8))
}

pub(super) async fn step<T>(
    stage: &'static str,
    deadline: Deadline,
    operation: impl Future<Output = Result<T, IdeviceError>>,
) -> Result<T, IdeviceError> {
    let started = Instant::now();
    tracing::debug!(
        stage,
        remaining_ms = deadline
            .saturating_duration_since(Deadline::now())
            .as_millis() as u64,
        "USB lockdown step started"
    );
    let result = tokio::time::timeout_at(deadline, operation).await;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    if !matches!(&result, Ok(Ok(_))) {
        tracing::warn!(
            stage,
            elapsed_ms,
            timed_out = result.is_err(),
            "USB lockdown step failed"
        );
    } else {
        tracing::debug!(stage, elapsed_ms, "USB lockdown step completed");
    }
    result.unwrap_or(Err(IdeviceError::Timeout))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn silent_lockdown_peer_times_out_and_releases_socket_before_reconnect() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut socket, mut peer) = tokio::io::duplex(64);
        let error = step(
            "silent lockdown",
            Deadline::now() + Duration::from_millis(10),
            async move {
                socket.write_all(b"request").await?;
                socket.read_u8().await?;
                Ok(())
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(error, IdeviceError::Timeout));
        let mut bytes = Vec::new();
        peer.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes, b"request");
        assert_eq!(
            step(
                "new lockdown",
                Deadline::now() + Duration::from_secs(1),
                async { Ok(42) }
            )
            .await
            .unwrap(),
            42
        );
    }

    #[tokio::test]
    async fn slow_successful_handshake_can_use_more_than_three_seconds_of_remaining_budget() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut client, mut peer) = tokio::io::duplex(64);
        let server = tokio::spawn(async move {
            assert_eq!(peer.read_u8().await.unwrap(), 1);
            // Fake the TLS completion boundary; no real TLS engine/device is
            // involved, so this tests deadline policy rather than TLS itself.
            tokio::time::sleep(Duration::from_millis(3500)).await;
            peer.write_u8(2).await.unwrap();
        });
        with_budget(Duration::from_secs(8), async {
            let outer_deadline = deadline();
            // Time spent before Session::start must also consume the budget.
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(deadline(), outer_deadline);
            step("lockdown connect", deadline(), async { Ok(()) })
                .await
                .unwrap();
            let started = Instant::now();
            let response = step("lockdown StartSession/TLS", deadline(), async {
                client.write_u8(1).await?;
                Ok(client.read_u8().await?)
            })
            .await
            .unwrap();
            assert_eq!(response, 2);
            assert!(started.elapsed() >= Duration::from_millis(3500));
        })
        .await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn later_phases_and_nested_scopes_cannot_reset_consumed_budget() {
        with_budget(Duration::from_millis(100), async {
            let original = deadline();
            tokio::time::sleep(Duration::from_millis(60)).await;
            with_budget(Duration::from_secs(8), async {
                assert_eq!(deadline(), original);
                let error = step("remaining TLS budget", deadline(), async {
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    Ok(())
                })
                .await
                .unwrap_err();
                assert!(matches!(error, IdeviceError::Timeout));
            })
            .await;
        })
        .await;
    }
}
