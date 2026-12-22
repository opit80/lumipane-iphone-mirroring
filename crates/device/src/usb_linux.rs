//! Linux lockdown lifecycle and recovery of an unchanged, validated USB record.
//! Never rotate credentials to recover a TLS/transport failure.

mod hotplug;
pub(crate) use hotplug::{appears, first_video_frame, media_ready, wait_for_setup, watch};

use std::{
    future::Future,
    io::{Read, Write},
    ops::{Deref, DerefMut},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use idevice::{
    IdeviceError, IdeviceService, lockdown::LockdownClient, pairing_file::PairingFile,
    provider::IdeviceProvider,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{Mutex, OwnedMutexGuard},
};

use crate::conn::NoDelayUsbmux;

const CLOSE_LIMIT: Duration = Duration::from_secs(1);
const MAX_RECORD: usize = 1024 * 1024;
const MISSING: &str = "missing PairRecordData in pair record response";
static LOCKDOWN: std::sync::OnceLock<Arc<Mutex<()>>> = std::sync::OnceLock::new();

#[path = "linux/lockdown_steps.rs"]
mod steps;

pub(crate) async fn with_budget<T>(limit: Duration, operation: impl Future<Output = T>) -> T {
    steps::with_budget(limit, operation).await
}

#[cfg(test)]
#[path = "linux/lockdown_tests.rs"]
mod deadline_tests;

pub(crate) async fn drain() {
    let _permit = LOCKDOWN
        .get_or_init(|| Arc::new(Mutex::new(())))
        .lock()
        .await;
}

/// Serialize only lockdown control sessions, not the live media/service sockets.
/// Drop transfers ownership to a bounded cleanup task, including on cancellation.
pub(crate) struct Session {
    client: Option<LockdownClient>,
    permit: Option<OwnedMutexGuard<()>>,
}

impl Deref for Session {
    type Target = LockdownClient;
    fn deref(&self) -> &Self::Target {
        self.client.as_ref().unwrap()
    }
}
impl DerefMut for Session {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.client.as_mut().unwrap()
    }
}

impl Session {
    pub(crate) async fn start(
        provider: &dyn IdeviceProvider,
        pairing: &PairingFile,
    ) -> Result<Self, IdeviceError> {
        // All phases share the caller's remaining budget (including record
        // lookup/identity diagnostics); no shorter per-phase cutoff.
        let deadline = steps::deadline();
        let permit = steps::step("lockdown serialization", deadline, async {
            Ok(LOCKDOWN
                .get_or_init(|| Arc::new(Mutex::new(())))
                .clone()
                .lock_owned()
                .await)
        }).await?;
        let client = steps::step("lockdown connect", deadline, LockdownClient::connect(provider)).await?;
        let mut session = Self {
            client: Some(client),
            permit: Some(permit),
        };
        steps::step("lockdown StartSession/TLS", deadline, session.start_session(pairing)).await?;
        Ok(session)
    }

    fn cleanup(&mut self) -> impl Future<Output = ()> + Send + 'static {
        let client = self.client.take();
        let permit = self.permit.take();
        async move {
            let _permit = permit;
            if let Some(mut client) = client {
                // A failed handshake may have consumed the socket already.
                if client.session_id.is_some() {
                    let stopped = tokio::time::timeout(CLOSE_LIMIT, client.stop_session()).await;
                    tracing::debug!(
                        success = matches!(stopped, Ok(Ok(()))),
                        "USB lockdown StopSession"
                    );
                }
                if let Some(mut socket) = client.idevice.get_socket() {
                    // AsyncWrite::shutdown on tokio-rustls sends close_notify.
                    let closed = tokio::time::timeout(CLOSE_LIMIT, socket.shutdown()).await;
                    tracing::debug!(
                        success = matches!(closed, Ok(Ok(()))),
                        "USB lockdown TLS shutdown"
                    );
                }
            }
        }
    }

    pub(crate) async fn finish(mut self) {
        // Joining is cancellable; the cleanup itself stays alive and owns the permit.
        let _ = tokio::spawn(self.cleanup()).await;
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.client.is_some()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(self.cleanup());
        }
    }
}

/// idevice 0.1.68's default IdeviceService::connect drops lockdown without
/// StopSession/shutdown. Preserve its service/SSL/UDID behavior with clean teardown.
pub(crate) async fn connect_service<T: IdeviceService>(
    provider: &dyn IdeviceProvider,
) -> Result<T, IdeviceError> {
    let pairing = provider.get_pairing_file().await?;
    let mut lockdown = Session::start(provider, &pairing).await?;
    let udid = lockdown
        .get_value(Some("UniqueDeviceID"), None)
        .await
        .ok()
        .and_then(|v| v.as_string().map(str::to_owned));
    let result = lockdown.start_service(T::service_name()).await;
    // Connect the service before StopSession; some services have short accept windows.
    let service = match result {
        Ok((port, ssl)) => provider.connect(port).await.map(|socket| (socket, ssl)),
        Err(error) => Err(error),
    };
    lockdown.finish().await;
    let (mut socket, ssl) = service?;
    if ssl {
        socket.start_session(&pairing, false).await?;
    } // Linux port supports iOS 27+.
    if let Some(udid) = udid {
        socket.set_udid(udid);
    }
    T::from_stream(socket).await
}

/// Unlike idevice::get_pair_record, retain usbmuxd's errno and all plist keys.
/// Its generic missing-data error also covers EACCES, which must never trigger a save.
pub(crate) async fn read_record(udid: &str) -> Result<Vec<u8>, IdeviceError> {
    let mut socket = crate::conn::usbmuxd_socket().await?;
    read_record_from(socket.as_mut(), udid).await
}

async fn read_record_from(
    socket: &mut dyn idevice::ReadWrite,
    udid: &str,
) -> Result<Vec<u8>, IdeviceError> {
    let mut request = plist::Dictionary::new();
    request.insert("MessageType".into(), "ReadPairRecord".into());
    request.insert("PairRecordID".into(), udid.into());
    let packet: Vec<u8> = idevice::usbmuxd::RawPacket::new(request, 1, 8, 0).into();
    socket.write_all(&packet).await?;
    let response = read_plist_frame(socket).await?;
    record_response(&response)
}

/// Bound the frame before allocation; idevice's Listen reader subtracts 16
/// without validating the advertised length.
async fn read_plist_frame(
    socket: &mut dyn idevice::ReadWrite,
) -> Result<plist::Dictionary, IdeviceError> {
    let mut header = [0; 16];
    socket.read_exact(&mut header).await?;
    let size = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
    if !(16..=MAX_RECORD).contains(&size) || header[4..] != [1, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0] {
        return Err(IdeviceError::UnexpectedResponse(
            "invalid usbmuxd plist header (length/version/message/tag)".into(),
        ));
    }
    let mut body = vec![0; size - 16];
    socket.read_exact(&mut body).await?;
    Ok(plist::from_bytes(&body)?)
}

fn record_response(response: &plist::Dictionary) -> Result<Vec<u8>, IdeviceError> {
    match response.get("PairRecordData") {
        Some(plist::Value::Data(bytes)) if !bytes.is_empty() => Ok(bytes.clone()),
        Some(plist::Value::Data(_)) => Err(IdeviceError::UnexpectedResponse(MISSING.into())),
        None if response
            .get("Number")
            .and_then(plist::Value::as_unsigned_integer)
            == Some(2) =>
        {
            Err(IdeviceError::UnexpectedResponse(MISSING.into()))
        }
        _ => Err(IdeviceError::UnexpectedResponse(
            "ReadPairRecord failed or malformed (not ENOENT)".into(),
        )),
    }
}

fn missing(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(cause.downcast_ref::<IdeviceError>(),
        Some(IdeviceError::UnexpectedResponse(message)) if message == MISSING)
    })
}

fn cache_path(udid: &str) -> Result<PathBuf> {
    // USB serials must never become path components supplied by the daemon.
    if udid.is_empty()
        || udid.len() > 64
        || !udid.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
    {
        bail!("invalid USB UDID for validated-record cache");
    }
    Ok(crate::paths::data_dir().join("usb-validated").join(format!(
        "{}.plist",
        udid.replace('-', "").to_ascii_lowercase()
    )))
}

fn check_private(metadata: &std::fs::Metadata, mode: u32) -> Result<()> {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: geteuid has no arguments or side effects.
    if metadata.uid() != unsafe { geteuid() } || metadata.mode() & 0o777 != mode {
        bail!("USB record cache must be owned by this user with mode {mode:o}");
    }
    Ok(())
}

fn private_dir(dir: &Path) -> Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let metadata = std::fs::symlink_metadata(dir)?;
    if !metadata.is_dir() {
        bail!("USB record directory is not a real directory");
    }
    check_private(&metadata, 0o700)
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("USB cache parent")?;
    private_dir(dir)?;
    let temporary = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)?;
        Ok(())
    })();
    let _ = std::fs::remove_file(temporary);
    result
}

fn load_private(path: &Path) -> Result<Vec<u8>> {
    private_dir(path.parent().context("USB cache parent")?)?;
    // Linux O_NOFOLLOW: refuse symlink targets, including races after lstat.
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(0x20000)
        .open(path)?;
    let metadata = file.metadata()?;
    check_private(&metadata, 0o600)?;
    if !metadata.is_file() || metadata.len() > MAX_RECORD as u64 {
        bail!("invalid USB cache file");
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_RECORD as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_RECORD {
        bail!("oversized USB cache file");
    }
    Ok(bytes)
}

fn check_identity(record: &PairingFile, udid: &str, buid: &str) -> Result<()> {
    if record.system_buid != buid || record.host_id.is_empty() {
        bail!(
            "cached USB identity belongs to a different usbmuxd BUID or has no HostID; refusing restore"
        );
    }
    if record
        .udid
        .as_ref()
        .is_some_and(|id| !crate::conn::same_udid(id, udid))
    {
        bail!("cached USB identity belongs to another UDID; refusing restore");
    }
    Ok(())
}

fn encode_cache(udid: &str, raw: Vec<u8>) -> Result<Vec<u8>> {
    let mut envelope = plist::Dictionary::new();
    envelope.insert("SourceUDID".into(), udid.into());
    envelope.insert("PairRecordData".into(), plist::Value::Data(raw));
    let mut bytes = Vec::new();
    plist::to_writer_binary(&mut bytes, &envelope)?;
    Ok(bytes)
}

fn decode_cache(bytes: &[u8], target: &str) -> Result<(String, Vec<u8>)> {
    let envelope: plist::Dictionary = plist::from_bytes(bytes)?;
    let source = envelope
        .get("SourceUDID")
        .and_then(plist::Value::as_string)
        .context("USB cache source UDID")?;
    if !crate::conn::same_udid(source, target) {
        bail!("USB cache belongs to another UDID");
    }
    let raw = envelope
        .get("PairRecordData")
        .and_then(plist::Value::as_data)
        .context("USB cache original bytes")?;
    Ok((source.into(), raw.into()))
}

/// Called only after this exact record completed StartSession and device queries.
pub(crate) fn remember_validated(provider: &NoDelayUsbmux, pairing: &PairingFile) -> Result<()> {
    let bytes = provider
        .last_read_record
        .lock()
        .unwrap()
        .clone()
        .context("no usbmuxd source record")?;
    // Do not promote a session-local fallback, or a different intervening read.
    if PairingFile::from_bytes(&bytes)?.serialize()? != pairing.clone().serialize()? {
        bail!("validated USB identity differs from source record");
    }
    write_private(
        &cache_path(&provider.udid)?,
        &encode_cache(&provider.udid, bytes)?,
    )
}

async fn restore_missing(udid: &str) -> Result<bool> {
    // Fresh check prevents overwriting a new/current record or writing on EACCES/TLS errors.
    match read_record(udid).await {
        Ok(_) => return Ok(false),
        Err(error) => {
            let error = anyhow!(error);
            if !missing(&error) {
                return Err(error);
            }
        }
    }
    let bytes = match load_private(&cache_path(udid)?) {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::warn!(%error, "no safe previously validated USB record for recovery");
            return Ok(false);
        }
    };
    // Bind the original usbmuxd spelling to the normalized cache filename;
    // case/separator variations must not create a second daemon record.
    let (source_udid, bytes) = decode_cache(&bytes, udid)?;
    let record = PairingFile::from_bytes(&bytes)?;
    let mut mux = crate::conn::usbmuxd().await?;
    check_identity(&record, udid, &mux.get_buid().await?)?;
    match read_record(&source_udid).await {
        Ok(_) => return Ok(false),
        Err(error) => {
            let error = anyhow!(error);
            if !missing(&error) {
                return Err(error);
            }
        }
    }
    mux.save_pair_record(&source_udid, bytes).await?;
    tracing::info!("USB validated record restored via usbmuxd SavePairRecord; retrying once");
    Ok(true)
}

/// usbmuxd can withhold its USB inventory entry after failed preflight. A
/// chosen UDID lets us recover without inventing a DeviceID or waiting for it.
/// Return whether the restore budget is spent; errors also consume it because
/// a failed/timed-out SavePairRecord response does not prove the save failed.
pub(crate) async fn before_inventory(udid: &str) -> bool {
    match tokio::time::timeout(Duration::from_secs(3), restore_missing(udid)).await {
        Ok(Ok(restored)) => restored,
        Ok(Err(error)) => {
            tracing::warn!(%error, "USB pre-inventory recovery unavailable");
            true
        }
        Err(_) => {
            tracing::warn!("USB pre-inventory recovery timed out");
            true
        }
    }
}

/// One restore and one retry maximum. A transport failure may have made usbmuxd
/// delete the record, so inspect its current state even when StartSession failed.
pub(crate) async fn with_recovery<T, F, Fut>(
    provider: &NoDelayUsbmux,
    budget_spent: bool,
    attempt: F,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    retry_once(
        attempt,
        || async {
            tokio::time::timeout(Duration::from_secs(3), restore_missing(&provider.udid))
                .await
                .context("USB record restore timed out")?
        },
        budget_spent,
    )
    .await
}

async fn retry_once<T, F, Fut, R, Recovery>(
    mut attempt: F,
    restore: R,
    budget_spent: bool,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
    R: FnOnce() -> Recovery,
    Recovery: Future<Output = Result<bool>>,
{
    match attempt().await {
        Ok(value) => Ok(value),
        Err(first) if budget_spent => Err(first),
        Err(first) => match restore().await {
            Ok(true) => attempt()
                .await
                .context("USB retry after restoring validated record"),
            Ok(false) => Err(first),
            Err(error) => {
                tracing::warn!(%error, "USB record recovery refused or failed");
                Err(first.context("USB validated record recovery unavailable"))
            }
        },
    }
}

/// XDG data root, without filesystem side effects.
pub(crate) fn data_home() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir)
                .join(".local/share")
        })
}

pub(crate) fn download_ddi(path: &Path, url: &str) -> Result<std::process::ExitStatus> {
    std::process::Command::new("curl")
        .args(["-fL", "--retry", "3", "--proto", "=https", "-o"])
        .arg(path)
        .arg(url)
        .status()
        .context("running curl")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        os::unix::fs::{PermissionsExt, symlink},
    };

    #[test]
    fn restore_rejects_changed_daemon_identity_and_other_devices() {
        let mut record = PairingFile {
            device_certificate: Vec::new().into(),
            host_certificate: Vec::new().into(),
            root_certificate: Vec::new().into(),
            host_private_key: Vec::new(),
            root_private_key: Vec::new(),
            host_id: "test-host".into(),
            system_buid: "test-daemon".into(),
            escrow_bag: None,
            wifi_mac_address: String::new(),
            udid: None,
        };
        assert!(check_identity(&record, "device-a", "test-daemon").is_ok());
        assert!(check_identity(&record, "device-a", "new-daemon").is_err());
        record.udid = Some("device-b".into());
        assert!(check_identity(&record, "device-a", "test-daemon").is_err());
        record.udid = Some("device-a".into());
        assert!(check_identity(&record, "device-a", "test-daemon").is_ok());
        record.host_id.clear();
        assert!(check_identity(&record, "device-a", "test-daemon").is_err());
    }

    #[tokio::test]
    async fn mux_read_preserves_original_bytes_and_classifies_wire_errors() {
        for response in [
            [(
                "PairRecordData",
                plist::Value::Data(b"original raw plist".to_vec()),
            )]
            .into_iter()
            .collect::<plist::Dictionary>(),
            [("Number", plist::Value::from(2))]
                .into_iter()
                .collect::<plist::Dictionary>(),
            [("Number", plist::Value::from(13))]
                .into_iter()
                .collect::<plist::Dictionary>(),
        ] {
            let (mut client, mut peer) = tokio::io::duplex(8192);
            let expected = record_response(&response);
            let server = tokio::spawn(async move {
                let length = peer.read_u32_le().await.unwrap();
                let mut packet = vec![0; length as usize];
                packet[..4].copy_from_slice(&length.to_le_bytes());
                peer.read_exact(&mut packet[4..]).await.unwrap();
                let request = idevice::usbmuxd::RawPacket::try_from(packet.as_slice()).unwrap();
                assert_eq!(
                    request
                        .plist
                        .get("MessageType")
                        .and_then(plist::Value::as_string),
                    Some("ReadPairRecord")
                );
                assert_eq!(
                    request
                        .plist
                        .get("PairRecordID")
                        .and_then(plist::Value::as_string),
                    Some("test-device")
                );
                let packet: Vec<u8> = idevice::usbmuxd::RawPacket::new(response, 1, 8, 0).into();
                peer.write_all(&packet).await.unwrap();
            });
            let actual = read_record_from(&mut client, "test-device").await;
            match (actual, expected) {
                (Ok(actual), Ok(expected)) => assert_eq!(actual, expected),
                (Err(actual), Err(expected)) => {
                    assert_eq!(actual.to_string(), expected.to_string())
                }
                _ => panic!("wire and pure response classifications differed"),
            }
            server.await.unwrap();
        }
    }

    #[test]
    fn read_pair_record_distinguishes_missing_from_access_and_protocol_errors() {
        for number in [0, 1, 2, 13] {
            let mut response = plist::Dictionary::new();
            response.insert("Number".into(), number.into());
            let error = anyhow!(record_response(&response).unwrap_err());
            assert_eq!(missing(&error), number == 2, "Number={number}");
        }
        let mut response = plist::Dictionary::new();
        assert!(!missing(&anyhow!(record_response(&response).unwrap_err())));
        response.insert("PairRecordData".into(), plist::Value::Data(Vec::new()));
        assert!(missing(&anyhow!(record_response(&response).unwrap_err())));
        response.insert("PairRecordData".into(), plist::Value::Data(vec![1, 2, 3]));
        assert_eq!(record_response(&response).unwrap(), [1, 2, 3]);
        for error in [
            IdeviceError::Timeout,
            IdeviceError::InvalidHostID,
            IdeviceError::UnexpectedResponse("TLS handshake EOF".into()),
        ] {
            assert!(!missing(&anyhow!(error)));
        }
    }

    #[tokio::test]
    async fn recovery_attempts_once_and_retries_only_after_successful_restore() {
        for (first_ok, restored, retry_ok, spent, expected_attempts, expected_restores) in [
            (true, true, true, false, 1, 0),
            (false, false, false, false, 1, 1),
            (false, true, true, false, 2, 1),
            (false, true, false, false, 2, 1),
            (false, true, true, true, 1, 0),
        ] {
            let attempts = Cell::new(0);
            let restores = Cell::new(0);
            let result = retry_once(
                || {
                    attempts.set(attempts.get() + 1);
                    std::future::ready(
                        if if attempts.get() == 1 {
                            first_ok
                        } else {
                            retry_ok
                        } {
                            Ok(())
                        } else {
                            Err(anyhow!("session failed"))
                        },
                    )
                },
                || {
                    restores.set(restores.get() + 1);
                    std::future::ready(Ok(restored))
                },
                spent,
            )
            .await;
            assert_eq!(attempts.get(), expected_attempts);
            assert_eq!(restores.get(), expected_restores);
            assert_eq!(result.is_ok(), first_ok || (!spent && restored && retry_ok));
        }
        let error = retry_once(
            || std::future::ready(Err::<(), _>(anyhow!("original TLS failure"))),
            || std::future::ready(Err(anyhow!("SavePairRecord denied"))),
            false,
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("original TLS failure"));
    }

    #[test]
    fn cache_paths_bind_one_udid_and_reject_traversal() {
        assert_eq!(
            cache_path("00008110-001A2B3C4D5E601E").unwrap(),
            cache_path("00008110001a2b3c4d5e601e").unwrap()
        );
        assert_ne!(
            cache_path("00008110-001A2B3C4D5E601E").unwrap(),
            cache_path("00008111-001A2B3C4D5E601E").unwrap()
        );
        for invalid in ["", "../outside", "a/b", "/absolute", "a\0b"] {
            assert!(cache_path(invalid).is_err());
        }
    }

    #[test]
    fn validated_cache_preserves_source_spelling_and_refuses_other_udid() {
        let source = "00008110-001A2B3C4D5E601E";
        let original = b"original plist with unknown fields".to_vec();
        let cache = encode_cache(source, original.clone()).unwrap();
        let (id, raw) = decode_cache(&cache, "00008110001a2b3c4d5e601e").unwrap();
        assert_eq!(
            id, source,
            "SavePairRecord must use the daemon's original identifier"
        );
        assert_eq!(raw, original);
        assert!(decode_cache(&cache, "00008111-001A2B3C4D5E601E").is_err());
        assert!(decode_cache(b"malformed cache", source).is_err());
    }

    #[test]
    fn cache_is_private_atomic_and_preserves_unknown_plist_keys() {
        let root = std::env::temp_dir().join(format!("lumipane-u2-{}", uuid::Uuid::new_v4()));
        let directory = root.join("usb-validated");
        let path = directory.join("test.plist");
        let bytes = b"unchanged original PairRecordData including unknown usbmuxd fields";
        write_private(&path, bytes).unwrap();
        assert_eq!(load_private(&path).unwrap(), bytes);
        assert_eq!(std::fs::metadata(&directory).unwrap().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load_private(&path).is_err());
        write_private(&path, b"replacement").unwrap();
        assert_eq!(load_private(&path).unwrap(), b"replacement");
        let link = directory.join("link.plist");
        symlink(&path, &link).unwrap();
        assert!(load_private(&link).is_err());
        let link_dir = root.join("link-directory");
        symlink(&directory, &link_dir).unwrap();
        assert!(write_private(&link_dir.join("escaped"), bytes).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn cancelled_lockdown_keeps_permit_through_stop_session_and_shutdown() {
        let gate = Arc::new(Mutex::new(()));
        let permit = gate.clone().lock_owned().await;
        let (socket, mut peer) = tokio::io::duplex(4096);
        let client = LockdownClient {
            idevice: idevice::Idevice::new(Box::new(socket), "test"),
            session_id: Some("test-session".into()),
        };
        drop(Session {
            client: Some(client),
            permit: Some(permit),
        });
        let length = tokio::time::timeout(Duration::from_secs(1), peer.read_u32())
            .await
            .unwrap()
            .unwrap();
        let mut bytes = vec![0; length as usize];
        peer.read_exact(&mut bytes).await.unwrap();
        let request: plist::Dictionary = plist::from_bytes(&bytes).unwrap();
        assert_eq!(
            request.get("Request").and_then(plist::Value::as_string),
            Some("StopSession")
        );
        assert_eq!(
            request.get("SessionID").and_then(plist::Value::as_string),
            Some("test-session")
        );
        assert!(
            gate.try_lock().is_err(),
            "next lockdown started before cleanup"
        );
        let mut response = Vec::new();
        plist::to_writer_xml(&mut response, &plist::Dictionary::new()).unwrap();
        peer.write_u32(response.len() as u32).await.unwrap();
        peer.write_all(&response).await.unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), peer.read(&mut [0]))
                .await
                .unwrap()
                .unwrap(),
            0
        );
        let _permit = tokio::time::timeout(Duration::from_secs(1), gate.lock())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn lockdown_cleanup_times_out_and_releases_permit() {
        let gate = Arc::new(Mutex::new(()));
        let permit = gate.clone().lock_owned().await;
        let (socket, mut peer) = tokio::io::duplex(4096);
        let client = LockdownClient {
            idevice: idevice::Idevice::new(Box::new(socket), "test"),
            session_id: Some("stalled-session".into()),
        };
        let session = Session {
            client: Some(client),
            permit: Some(permit),
        };
        // Peer never replies to StopSession. Cleanup must still shut down its
        // write side, release serialization, and permit the next USB session.
        tokio::time::timeout(Duration::from_secs(3), session.finish())
            .await
            .unwrap();
        assert!(gate.try_lock().is_ok());
        tokio::time::timeout(Duration::from_secs(1), peer.read_to_end(&mut Vec::new()))
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    #[ignore = "real iPhone"]
    async fn usb_wifi_usb_roundtrip_preserves_pair_record() {
        let udid = std::env::var("MIRROR_TEST_UDID")
            .expect("set MIRROR_TEST_UDID to the attached, trusted phone");
        let dev = crate::conn::usb_device_for(Some(&udid)).await.unwrap();
        let provider = NoDelayUsbmux::new(&dev);
        let before = read_record(&dev.udid).await.unwrap();
        let pairing = provider.get_pairing_file().await.unwrap();
        let mut session = Session::start(&provider, &pairing).await.unwrap();
        let actual = session
            .get_value(Some("UniqueDeviceID"), None)
            .await
            .unwrap();
        assert!(crate::conn::same_udid(actual.as_string().unwrap(), &udid));
        session.finish().await;
        remember_validated(&provider, &pairing).unwrap();
        let tunnel = crate::conn::open_tunnel(&provider).await.unwrap();
        drop(tunnel);
        let mut paired = crate::wifi::load_paired().await;
        paired.retain(|p| crate::conn::same_udid(&p.info.udid, &udid));
        assert_eq!(
            paired.len(),
            1,
            "pair Wi-Fi in Lumipane once before running this test"
        );
        let (address, port, index) = crate::wifi::discover(&paired, Duration::from_secs(5))
            .unwrap()
            .expect("phone on same LAN");
        let tunnel = crate::wifi::open_tunnel(address, port, &mut paired[index].record)
            .await
            .unwrap();
        drop(tunnel);
        // No Pair, DeletePairRecord, or credential mutation in this test.
        with_recovery(&provider, false, || async {
            let pairing = provider.get_pairing_file().await?;
            Session::start(&provider, &pairing).await?.finish().await;
            Ok(())
        })
        .await
        .unwrap();
        let dev = crate::conn::usb_device_for(Some(&udid)).await.unwrap();
        let tunnel = crate::conn::open_tunnel(&NoDelayUsbmux::new(&dev))
            .await
            .unwrap();
        drop(tunnel);
        assert_eq!(read_record(&udid).await.unwrap(), before);
    }

    #[tokio::test]
    #[ignore = "real iPhone"]
    async fn restore_missing_record_from_validated_cache_without_pairing() {
        // Recovery-only probe: do not delete a record to arrange this test.
        let udid = std::env::var("MIRROR_TEST_UDID").expect("set MIRROR_TEST_UDID");
        let dev = crate::conn::usb_device_for(Some(&udid)).await.unwrap();
        assert!(missing(&anyhow!(
            read_record(&dev.udid)
                .await
                .expect_err("requires an already missing usbmuxd record")
        )));
        let provider = NoDelayUsbmux::new(&dev);
        assert!(restore_missing(&provider.udid).await.unwrap());
        let pairing = provider.get_pairing_file().await.unwrap();
        Session::start(&provider, &pairing)
            .await
            .unwrap()
            .finish()
            .await;
    }
}
