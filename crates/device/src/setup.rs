//! Bounded connection steps; never used in the streaming hot path.

#[cfg(target_os = "linux")]
#[path = "linux/setup.rs"]
mod linux;

use std::{fmt, future::Future, time::{Duration, Instant}};

use anyhow::Result;

#[derive(Debug)]
struct Failure {
    stage: &'static str,
    timed_out: bool,
    source: anyhow::Error,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.stage, if self.timed_out { "timed out" } else { "failed" })
    }
}

impl std::error::Error for Failure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> { Some(self.source.as_ref()) }
}

fn failure(stage: &'static str, error: anyhow::Error, deadline: bool) -> anyhow::Error {
    let timed_out = deadline || error.chain().any(|e| {
        e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::TimedOut)
            || matches!(e.downcast_ref::<idevice::IdeviceError>(), Some(idevice::IdeviceError::Timeout))
            || e.downcast_ref::<Failure>().is_some_and(|e| e.timed_out)
    });
    Failure { stage, timed_out, source: error }.into()
}

pub(crate) async fn step<T, E: Into<anyhow::Error>>(
    stage: &'static str,
    limit: Duration,
    operation: impl Future<Output = std::result::Result<T, E>>,
) -> Result<T> {
    let started = Instant::now();
    tracing::info!(stage, timeout_ms = limit.as_millis() as u64, "connection step started");
    let result = match tokio::time::timeout(limit, operation).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(failure(stage, error.into(), false)),
        Err(error) => Err(failure(stage, error.into(), true)),
    };
    let elapsed_ms = started.elapsed().as_millis() as u64;
    match &result {
        Ok(_) => tracing::info!(stage, elapsed_ms, "connection step completed"),
        Err(error) => tracing::warn!(stage, elapsed_ms,
            timed_out = error.downcast_ref::<Failure>().is_some_and(|e| e.timed_out),
            error = %format!("{error:#}"), "connection step failed"),
    }
    result
}

/// Stage, failure kind and (unless it timed out) the cause, on one line: the
/// status page and onboarding look in the cause for what the user must do
/// (Developer Mode, Apple Devices, Trust…). The complete chain is logged.
pub(crate) fn summary(error: &anyhow::Error) -> String {
    if error.chain().any(|e| e.is::<crate::wifi::PairingDeferred>()) {
        return crate::wifi::PAIRING_DEFERRED.into();
    }
    if error.chain().any(|e| e.is::<crate::wifi::PairingRejected>()) {
        return crate::wifi::PAIRING_REJECTED.into();
    }
    #[cfg(target_os = "linux")]
    if let Some(hint) = linux::recovery_hint(error) { return hint; }
    if let Some(failed) = error.chain().filter_map(|e| e.downcast_ref::<Failure>()).last() {
        if failed.stage == "connection setup" && !failed.timed_out {
            summary(&failed.source)
        } else if failed.timed_out {
            failed.to_string()
        } else {
            first_line(&format!("{failed}: {:#}", failed.source), 240)
        }
    } else {
        first_line(&error.to_string(), 140)
    }
}

fn first_line(text: &str, limit: usize) -> String {
    text.lines().next().unwrap_or("connection failed").chars().take(limit).collect()
}

pub(crate) fn retry_media(error: &anyhow::Error) -> bool {
    let Some(failed) = error.downcast_ref::<Failure>() else { return false; };
    // A protocol refusal is not repaired by repeating the same offer.
    failed.timed_out || failed.source.chain().any(|e| {
        e.downcast_ref::<std::io::Error>().is_some_and(|e| matches!(e.kind(),
            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::UnexpectedEof))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_keep_the_stage_kind_and_original_cause() {
        for (kind, timeout) in [
            (std::io::ErrorKind::TimedOut, true),
            (std::io::ErrorKind::ConnectionRefused, false),
        ] {
            let error = failure("displayservice TCP", std::io::Error::new(kind, "original cause").into(), false);
            assert_eq!(summary(&error.context("USB setup")),
                if timeout { "displayservice TCP timed out" } else { "displayservice TCP failed: original cause" });
            let error = failure("test", std::io::Error::new(kind, "original cause").into(), false);
            assert!(format!("{error:#}").contains("original cause"));
        }
        assert_eq!(summary(&anyhow::anyhow!("no USB device\nextra detail")), "no USB device");
        let error = failure("audio", idevice::IdeviceError::Timeout.into(), false);
        assert_eq!(summary(&error), "audio timed out");
        assert!(retry_media(&error));
        let outer = failure("connection setup", error, false);
        assert_eq!(summary(&outer), "audio timed out");
        let outer = failure("connection setup", anyhow::anyhow!("chosen iPhone not detected on USB"), false);
        assert_eq!(summary(&outer), "chosen iPhone not detected on USB");
        let error = failure("audio", idevice::IdeviceError::UnexpectedResponse("requires iOS 27".into()).into(), false);
        assert!(!retry_media(&error));
    }

    #[test]
    fn summary_keeps_the_cause_the_user_can_act_on() {
        let error = failure("USB device details",
            anyhow::anyhow!("Developer Mode is off: Settings > Privacy & Security > Developer Mode"), false);
        assert_eq!(summary(&error),
            "USB device details failed: Developer Mode is off: Settings > Privacy & Security > Developer Mode");
        let refused = std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused");
        let error = failure("usbmuxd device list",
            anyhow::Error::from(refused).context("cannot reach Apple Mobile Device Service on 127.0.0.1:27015"), false);
        assert!(summary(&error).contains("127.0.0.1:27015"));
    }

    #[tokio::test]
    async fn stalled_step_is_bounded_and_success_is_unchanged() {
        let error = step("audio startmediastream", Duration::from_millis(10),
            std::future::pending::<Result<()>>()).await.unwrap_err();
        assert_eq!(summary(&error), "audio startmediastream timed out");
        assert_eq!(step("test", Duration::from_secs(1), async { Ok::<_, anyhow::Error>(42) }).await.unwrap(), 42);
    }
}
