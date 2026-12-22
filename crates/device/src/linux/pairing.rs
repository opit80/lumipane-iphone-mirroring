//! Linux pairing diagnostics and native recovery messages.
//! Session setup restores unchanged validated records through usb_linux;
//! new Pair requests remain an explicit idevicepair recovery step.

use super::*;

pub(crate) async fn log_usb_identity(record: &idevice::pairing_file::PairingFile) {
    let daemon_buid = tokio::time::timeout(Duration::from_secs(1), async {
        usbmuxd().await?.get_buid().await
    })
    .await;
    match daemon_buid {
        Ok(Ok(buid)) => {
            let buid_matches = record.system_buid == buid;
            // HostID is an identifier, not a credential. Never log PairingFile:
            // its Debug representation includes private keys and EscrowBag.
            tracing::info!(host_id = %record.host_id, buid_matches,
                host_certificate_is_root = record.host_certificate == record.root_certificate,
                "USB lockdown identity (Lumipane: record BUID/rustls; usbmuxd: daemon BUID/OpenSSL)");
            if !buid_matches {
                tracing::warn!(
                    "USB pairing SystemBUID differs from usbmuxd ReadBUID; Lumipane and usbmuxd preflight use different StartSession identities"
                );
            }
        }
        Ok(Err(error)) => tracing::warn!(%error, "USB pairing BUID diagnostic unavailable"),
        Err(_) => tracing::warn!("USB pairing BUID diagnostic timed out; continuing without it"),
    }
}

pub(super) const MUX_HELP: &str = "cannot reach usbmuxd";

pub(super) fn log_repair(udid: &str, host_id: &str) {
    tracing::warn!(udid, %host_id, "USB Trust repair sends lockdown Pair with ReadBUID; regenerating certificates");
}

pub(super) fn host_name() -> String {
    std::env::var("HOSTNAME").unwrap_or_else(|_| "Linux PC".into())
}

pub(super) fn log_save(udid: &str, record: &idevice::pairing_file::PairingFile, buid: &str) {
    tracing::info!(udid, host_id = %record.host_id, buid_matches = record.system_buid == buid, "USB Trust repair sends SavePairRecord to usbmuxd");
}

pub(super) fn log_saved(class: &str, udid: &str) {
    tracing::info!("{class} {udid} paired again with this PC (stored by usbmuxd)");
}

pub(super) fn log_fallback(class: &str, udid: &str, e: &idevice::IdeviceError) {
    tracing::info!(
        "{class} {udid} paired again with this PC (usbmuxd refused it: {e}; kept by Lumipane)"
    );
}

#[cfg(test)]
mod tests {
    use idevice::pairing_file::PairingFile;

    #[test]
    fn serialized_record_preserves_usbmuxd_identity_certificates_and_usb_extras() {
        // Synthetic bytes test the pinned crate's plist/PEM conversion, not
        // cryptographic validity or acceptance by an actual phone.
        let certificate = vec![0x30, 0x82, 0x00, 0x80];
        let record = PairingFile {
            device_certificate: certificate.clone().into(),
            host_certificate: certificate.clone().into(),
            root_certificate: certificate.clone().into(),
            host_private_key: b"-----BEGIN PRIVATE KEY-----\nMIIAgA==\n-----END PRIVATE KEY-----\n"
                .to_vec(),
            root_private_key: b"-----BEGIN PRIVATE KEY-----\nMIIAgA==\n-----END PRIVATE KEY-----\n"
                .to_vec(),
            host_id: "TEST-HOST-ID".into(),
            system_buid: "TEST-DAEMON-BUID".into(),
            wifi_mac_address: "00:11:22:33:44:55".into(),
            escrow_bag: Some(vec![1, 2, 3]),
            udid: None,
        };
        let bytes = record.clone().serialize().unwrap();
        let raw = plist::Value::from_reader(std::io::Cursor::new(&bytes)).unwrap();
        let raw = raw.as_dictionary().unwrap();
        assert_eq!(
            raw.get("SystemBUID").unwrap().as_string(),
            Some("TEST-DAEMON-BUID")
        );
        assert_eq!(raw.get("HostID").unwrap().as_string(), Some("TEST-HOST-ID"));
        assert_eq!(
            raw.get("WiFiMACAddress").unwrap().as_string(),
            Some("00:11:22:33:44:55")
        );
        assert_eq!(
            raw.get("EscrowBag").unwrap().as_data(),
            Some([1, 2, 3].as_slice())
        );
        for key in [
            "DeviceCertificate",
            "HostCertificate",
            "RootCertificate",
            "HostPrivateKey",
            "RootPrivateKey",
        ] {
            assert!(
                raw.get(key)
                    .unwrap()
                    .as_data()
                    .unwrap()
                    .starts_with(b"-----BEGIN ")
            );
        }
        let restored = PairingFile::from_bytes(&bytes).unwrap();
        assert_eq!(restored.device_certificate.as_ref(), certificate);
        assert_eq!(restored.host_certificate, record.host_certificate);
        assert_eq!(restored.root_certificate, record.root_certificate);
        assert_eq!(restored.host_private_key, record.host_private_key);
        assert_eq!(restored.root_private_key, record.root_private_key);
    }
}
