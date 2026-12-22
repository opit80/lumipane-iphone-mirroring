//! Linux integration for the shared setup module.

#[cfg(test)]
use super::*;

pub(super) fn recovery_hint(error: &anyhow::Error) -> Option<String> {
    error
        .chain()
        .find_map(|e| e.downcast_ref::<crate::conn::UsbRecoveryError>())
        .map(ToString::to_string)
}
#[cfg(test)]
mod tests {
    #[cfg(test)]
    use super::*;
    #[test]
    fn linux_socket_errno_classification_survives_idevice_wrapping() {
        // Linux errno values, not Winsock WSAE* numbers. thiserror exposes
        // IdeviceError::Socket's io::Error as a source, so kind() still works.
        for (errno, timeout, retry) in [
            (110, true, true),  // ETIMEDOUT
            (104, false, true), // ECONNRESET
            (103, false, true), // ECONNABORTED
            (111, false, true), // ECONNREFUSED
            (32, false, true),  // EPIPE
            (13, false, false), // EACCES: a policy refusal is not transient I/O
        ] {
            let error = idevice::IdeviceError::Socket(std::io::Error::from_raw_os_error(errno));
            let error = failure(
                "network",
                anyhow::Error::from(error).context("device socket"),
                false,
            );
            let text = summary(&error);
            if timeout {
                assert_eq!(text, "network timed out");
            } else {
                assert!(text.starts_with("network failed: device socket"), "{text}");
            }
            assert_eq!(retry_media(&error), retry, "errno={errno}");
        }
    }
}
