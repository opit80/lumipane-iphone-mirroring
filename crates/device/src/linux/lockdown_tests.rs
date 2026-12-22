use super::*;
use std::pin::Pin;

#[derive(Debug)]
struct SilentPhone(std::sync::Mutex<Option<tokio::io::DuplexStream>>);

impl IdeviceProvider for SilentPhone {
    fn connect(
        &self,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<idevice::Idevice, IdeviceError>> + Send>> {
        assert_eq!(port, 62078);
        let socket = self.0.lock().unwrap().take().unwrap();
        Box::pin(async move { Ok(idevice::Idevice::new(Box::new(socket), "KP1 fake phone")) })
    }
    fn label(&self) -> &str {
        "KP1 fake phone"
    }
    fn get_pairing_file(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<PairingFile, IdeviceError>> + Send>> {
        panic!("Session::start receives its pairing record explicitly")
    }
}

#[tokio::test]
async fn actual_lockdown_start_bounds_silent_phone_and_releases_reconnect_gate() {
    let (socket, mut peer) = tokio::io::duplex(4096);
    let provider = SilentPhone(std::sync::Mutex::new(Some(socket)));
    // No cryptographic exchange occurs: the peer ignores ProductVersion,
    // which idevice requests before StartSession/TLS.
    let pairing = PairingFile {
        device_certificate: Vec::new().into(),
        host_certificate: Vec::new().into(),
        root_certificate: Vec::new().into(),
        host_private_key: Vec::new(),
        root_private_key: Vec::new(),
        host_id: "fake-host".into(),
        system_buid: "fake-daemon".into(),
        escrow_bag: None,
        wifi_mac_address: String::new(),
        udid: None,
    };
    let start = tokio::spawn(async move {
        with_budget(
            Duration::from_millis(150),
            Session::start(&provider, &pairing),
        )
        .await
    });
    let len = peer.read_u32().await.unwrap();
    let mut bytes = vec![0; len as usize];
    peer.read_exact(&mut bytes).await.unwrap();
    let request: plist::Dictionary = plist::from_bytes(&bytes).unwrap();
    assert_eq!(
        request.get("Key").and_then(plist::Value::as_string),
        Some("ProductVersion")
    );
    let error = tokio::time::timeout(Duration::from_secs(4), start)
        .await
        .unwrap()
        .unwrap()
        .err()
        .expect("silent lockdown connected");
    assert!(matches!(error, IdeviceError::Timeout));
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), peer.read(&mut [0]))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    let _next = tokio::time::timeout(Duration::from_secs(1), LOCKDOWN.get().unwrap().lock())
        .await
        .unwrap();
}
