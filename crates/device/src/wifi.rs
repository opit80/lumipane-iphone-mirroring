//! Wi-Fi transport: a RemotePairing record created once over USB, Bonjour
//! discovery of `_remotepairing._tcp`, and a TLS-PSK CDTunnel over TCP that
//! ends in the same userspace stack (and the same [`Tunnel`]) as USB.
//!
//! Flow (idevice `remote_pairing`, same as pymobiledevice3 / Pane):
//! 1. USB, once: `com.apple.dt.remotepairingdeviced.lockdown` pair-setup. The
//!    USB link is already trusted, so iOS shows no prompt. The record holds our
//!    keys and the device's `altIRK`.
//! 2. Wi-Fi: browse `_remotepairing._tcp.local.`; an answer is ours only if its
//!    `authTag` = SipHash(altIRK, identifier). Nothing is sent to other devices.
//! 3. TCP to the advertised port, pair-*verify* (never pair-setup: a stale
//!    record must fail, not raise a PIN prompt), `createListener`, TLS-PSK to
//!    the listener port, CDTunnel handshake, userspace TCP/UDP, RSD.
//!
//! Limitation: the tunnel is TCP, so the video's UDP rides inside TCP. Wi-Fi
//! loss becomes retransmission delay (head-of-line blocking) rather than a
//! dropped frame. Apple's QUIC tunnel avoids that; idevice 0.1.68 has no QUIC.

#[cfg(not(target_os = "linux"))]
use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    time::{Duration, Instant},
};
#[cfg(target_os = "linux")]
use std::{net::{IpAddr, SocketAddr}, path::PathBuf, time::Instant};
#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(not(target_os = "linux"))]
use anyhow::{Context, Result, anyhow, bail};
#[cfg(target_os = "linux")]
use anyhow::{Context, Result, bail};
#[cfg(not(target_os = "linux"))]
use idevice::{
    IdeviceService, ReadWrite,
    provider::IdeviceProvider,
    remote_pairing::{
        PeerDevice, RemotePairingClient, RemotePairingLockdownService, RpPairingFile, RpPairingSocket,
        connect_tls_psk_tunnel_native,
    },
    rsd::RsdHandshake,
};
#[cfg(target_os = "linux")]
use idevice::{ReadWrite, provider::IdeviceProvider, remote_pairing::{PeerDevice, RemotePairingLockdownService, RpPairingFile}, rsd::RsdHandshake};

use crate::{conn::Tunnel, session::DeviceInfo};
mod identity;
mod store;
mod verify;
use identity::DeviceIdentity;
use verify::{Observed, Response};

/// Recovery text shared by setup, reconnect policy and the status page.
pub const PAIRING_REJECTED: &str = "Wi-Fi pairing was rejected; connect and unlock your iPhone over USB to pair again";
pub(crate) const PAIRING_DEFERRED: &str = "Wi-Fi pairing is temporarily unavailable; retrying automatically";

#[derive(Debug)]
pub(crate) struct PairingDeferred;
impl std::fmt::Display for PairingDeferred {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(PAIRING_DEFERRED) }
}
impl std::error::Error for PairingDeferred {}

#[derive(Default)]
struct RetryRecords(Vec<(String, Vec<u8>, u32, Instant)>);
impl RetryRecords {
    fn defer(&mut self, record: &RpPairingFile, response: Response, now: Instant) {
        let index = self.0.iter().position(|(id, key, _, _)| id == record.identifier() && *key == record.public_key_bytes());
        let attempts = index.map_or(0, |i| self.0[i].2.saturating_add(1));
        let delay = Duration::from_secs((30u64 << attempts.min(4)).min(300));
        let delay = delay.max(response.retry.unwrap_or_default());
        let entry = (record.identifier().to_string(), record.public_key_bytes(), attempts, now + delay);
        if let Some(i) = index { self.0[i] = entry; } else { self.0.push(entry); }
    }

    fn waiting(&self, record: &RpPairingFile, now: Instant) -> bool {
        self.0.iter().any(|(id, key, _, until)| id == record.identifier() && *key == record.public_key_bytes() && *until > now)
    }

    fn accept(&mut self, record: &RpPairingFile) {
        self.0.retain(|(id, key, _, _)| id != record.identifier() || *key != record.public_key_bytes());
    }
}
static RETRIES: std::sync::Mutex<RetryRecords> = std::sync::Mutex::new(RetryRecords(Vec::new()));

pub(crate) fn deferred(record: &RpPairingFile) -> bool {
    RETRIES.lock().unwrap().waiting(record, Instant::now())
}

fn accepted(record: &RpPairingFile) {
    REJECTED.lock().unwrap().accept(record);
    RETRIES.lock().unwrap().accept(record);
}

#[derive(Default)]
struct RejectedRecords(Vec<(String, Vec<u8>)>);

impl RejectedRecords {
    fn contains(&self, record: &RpPairingFile) -> bool {
        self.0.iter().any(|(id, key)| id == record.identifier() && *key == record.public_key_bytes())
    }

    fn reject(&mut self, record: &RpPairingFile) {
        if !self.contains(record) {
            self.0.push((record.identifier().to_string(), record.public_key_bytes()));
        }
    }

    fn accept(&mut self, record: &RpPairingFile) {
        self.0.retain(|(id, key)| id != record.identifier() || *key != record.public_key_bytes());
    }
}

// Process-local: never delete a user's record on a network error. A successful
// USB pair-setup creates new keys, so the replacement is immediately eligible.
static REJECTED: std::sync::Mutex<RejectedRecords> = std::sync::Mutex::new(RejectedRecords(Vec::new()));

#[derive(Debug)]
pub(crate) struct PairingRejected(Option<idevice::IdeviceError>);

impl PairingRejected {
    pub(crate) fn waiting() -> Self { Self(None) }
}

impl std::fmt::Display for PairingRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(PAIRING_REJECTED) }
}

impl std::error::Error for PairingRejected {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.as_ref().map(|e| e as &(dyn std::error::Error + 'static))
    }
}

pub(crate) fn rejected(record: &RpPairingFile) -> bool {
    REJECTED.lock().unwrap().contains(record)
}

#[cfg(test)]
pub(crate) fn reject_for_test(record: &RpPairingFile) {
    let _ = pair_verify_error(record, Response { stage: verify::Stage::Identity, code: Some(2), retry: None },
        idevice::remote_pairing::errors::RemotePairingError::PairVerifyFailed.into());
}

/// A record that holds a (made-up) phone identity, as one paired now would.
#[cfg(test)]
pub(crate) fn verifiable_for_test(record: RpPairingFile) -> RpPairingFile {
    use identity::tests::{PHONE_ID, identity, phone};
    remember(&record, identity(&phone(), PHONE_ID));
    record
}

fn check_pairing(record: &RpPairingFile) -> Result<()> {
    if rejected(record) { return Err(PairingRejected(None).into()); }
    if deferred(record) { return Err(PairingDeferred.into()); }
    Ok(())
}

fn pair_verify_error(record: &RpPairingFile, response: Response, error: idevice::IdeviceError) -> anyhow::Error {
    if response.rejected() {
        REJECTED.lock().unwrap().reject(record);
        PairingRejected(Some(error)).into()
    } else if verify_rejected(&error) || matches!(&error, idevice::IdeviceError::RemotePairing(
        idevice::remote_pairing::errors::RemotePairingError::PairingRejected(_)
    )) || response.code.is_some() {
        RETRIES.lock().unwrap().defer(record, response, Instant::now());
        anyhow::Error::from(error).context(format!("RemotePairing {:?}, TLV error {:?}, retry {:?}", response.stage, response.code, response.retry)).context(PairingDeferred)
    } else {
        anyhow::Error::from(error).context(format!("RemotePairing {:?} failed", response.stage))
    }
}

fn verify_rejected(error: &idevice::IdeviceError) -> bool {
    matches!(error, idevice::IdeviceError::RemotePairing(
        idevice::remote_pairing::errors::RemotePairingError::PairVerifyFailed
    ))
}

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::{Address, discover, open_tunnel};
#[cfg(not(target_os = "linux"))]
pub type Address = IpAddr;

const SERVICE_TYPE: &str = "_remotepairing._tcp.local.";

#[cfg(target_os = "linux")]
pub(crate) use linux::{linux_discovery_help, open_service_tunnel, probe};

/// Name this PC gives itself in the pairing record. Kept as-is across the
/// rename to Lumipane: existing records were made with it.
pub fn hostname() -> String {
    #[cfg(not(target_os = "linux"))]
    let pc = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "pc".into());
    #[cfg(target_os = "linux")]
    let pc = linux::hostname();
    format!("iphone-mirror-{pc}")
}

fn store_dir() -> PathBuf {
    crate::paths::data_dir().join("wifi")
}

fn record_path(udid: &str) -> PathBuf {
    store_dir().join(format!("{udid}.rppairing"))
}

fn info_path(udid: &str) -> PathBuf {
    store_dir().join(format!("{udid}.info"))
}

/// A device we can reach over Wi-Fi: its pairing record and the device
/// details last seen over USB (lockdown is not available over Wi-Fi).
pub struct Paired {
    pub record: RpPairingFile,
    pub info: DeviceInfo,
}

/// Whether there is a Wi-Fi pairing for `udid` that can verify the phone:
/// one that holds the phone's identity. An older one is made again the next
/// time the phone is on USB.
pub fn has_record(udid: &str) -> bool {
    std::fs::read(record_path(udid)).ok().is_some_and(|bytes| {
        identity::read(&bytes).is_some() && RpPairingFile::from_bytes(&bytes).is_ok()
    })
}

/// Every device with a stored pairing record that can verify the phone.
pub async fn load_paired() -> Vec<Paired> {
    let Ok(dir) = std::fs::read_dir(store_dir()) else { return Vec::new() };
    let mut out = Vec::new();
    for e in dir.flatten() {
        let path = e.path();
        if path.extension().is_none_or(|x| x != "rppairing") {
            continue;
        }
        let Some(udid) = path.file_stem().and_then(|s| s.to_str()).map(str::to_string) else { continue };
        let Ok(bytes) = tokio::fs::read(&path).await else { continue };
        let Ok(record) = RpPairingFile::from_bytes(&bytes) else { continue };
        let Some(who) = identity::read(&bytes) else {
            let mut told = PREDATES.lock().unwrap();
            if !told.contains(&udid) {
                tracing::info!("Wi-Fi pairing for {udid} predates phone verification: plug it in once to renew it");
                told.push(udid);
            }
            continue;
        };
        let Some(info) = read_info(&udid) else { continue };
        remember(&record, who);
        out.push(Paired { record, info });
    }
    out
}

/// Records already reported as too old (load_paired runs on every poll).
static PREDATES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The phone identity of each record in use, keyed like the quarantines by
/// the record's identifier and our public key: the tunnel code is handed
/// only the record.
static IDENTITIES: std::sync::Mutex<Vec<(String, Vec<u8>, DeviceIdentity)>> = std::sync::Mutex::new(Vec::new());

fn remember(record: &RpPairingFile, who: DeviceIdentity) {
    let (id, key) = (record.identifier(), record.public_key_bytes());
    let mut all = IDENTITIES.lock().unwrap();
    all.retain(|(i, k, _)| i != id || *k != key);
    all.push((id.to_string(), key, who));
}

fn identity_of(record: &RpPairingFile) -> Option<DeviceIdentity> {
    let (id, key) = (record.identifier(), record.public_key_bytes());
    IDENTITIES.lock().unwrap().iter().find(|(i, k, _)| i == id && *k == key).map(|(_, _, who)| who.clone())
}

/// The phone `record` was paired with, or why Wi-Fi can't use the record.
fn expected_identity(record: &RpPairingFile) -> Result<DeviceIdentity> {
    identity_of(record).ok_or_else(|| {
        anyhow::anyhow!("this Wi-Fi pairing does not hold the iPhone's identity: connect the iPhone by USB once to renew it")
    })
}

/// After `validate_pairing`, before `createListener`: the peer must have
/// signed the exchange with the paired phone's key. A failure is not the
/// phone rejecting this PC (no quarantine, no USB recovery): something else
/// answered in its name.
fn prove_identity(transcript: &std::sync::Mutex<verify::Transcript>, shared: &[u8], who: &DeviceIdentity, peer: &dyn std::fmt::Display) -> Result<()> {
    let proved = {
        let t = transcript.lock().unwrap();
        matches!((&t.verify_m1, &t.verify_m2), (Some(m1), Some(m2)) if identity::verify_m2(m1, m2, shared, who))
    };
    if !proved {
        tracing::warn!(%peer, "Wi-Fi: the device answering for the iPhone could not prove it is the paired one; not connecting");
        bail!("the device at {peer} could not prove it is your iPhone: not connecting");
    }
    tracing::info!("Wi-Fi: the phone proved its identity");
    Ok(())
}

/// Remember the USB-side device details for later Wi-Fi sessions.
pub fn save_info(info: &DeviceInfo) -> Result<()> {
    std::fs::create_dir_all(store_dir())?;
    let text = format!(
        "name={}\nproduct_type={}\nios_version={}\nscreen_w={}\nscreen_h={}\n",
        info.name, info.product_type, info.ios_version, info.screen_w, info.screen_h
    );
    std::fs::write(info_path(&info.udid), text)?;
    Ok(())
}

/// Every iPhone Lumipane has connected to over USB (and so can find on
/// Wi-Fi), as last seen.
pub fn known() -> Vec<DeviceInfo> {
    let Ok(dir) = std::fs::read_dir(store_dir()) else { return Vec::new() };
    dir.flatten()
        .filter_map(|e| {
            let path = e.path();
            (path.extension()? == "info").then_some(())?;
            read_info(path.file_stem()?.to_str()?)
        })
        .collect()
}

/// Forget an iPhone: its Wi-Fi pairing and details. It can be used again
/// after a USB connection.
pub fn forget(udid: &str) -> Result<()> {
    for p in [record_path(udid), info_path(udid)] {
        match std::fs::remove_file(&p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("remove {}", p.display()));
            }
            _ => {}
        }
    }
    Ok(())
}

fn read_info(udid: &str) -> Option<DeviceInfo> {
    let text = std::fs::read_to_string(info_path(udid)).ok()?;
    let get = |k: &str| text.lines().find_map(|l| l.strip_prefix(&format!("{k}="))).map(str::to_string);
    Some(DeviceInfo {
        udid: udid.to_string(),
        name: get("name")?,
        product_type: get("product_type").unwrap_or_default(),
        ios_version: get("ios_version").unwrap_or_default(),
        screen_w: get("screen_w")?.parse().ok()?,
        screen_h: get("screen_h")?.parse().ok()?,
        transport: crate::session::Transport::Wifi,
        device_color: String::new(),
        enclosure_color: String::new(),
    })
}

/// Marks the reason of the last failed pairing in a session error.
pub const LAST_PAIRING_FAILED: &str = "last Wi-Fi pairing failed: ";

fn failure_path() -> PathBuf {
    store_dir().join("last-pairing-error.txt")
}

/// Why the last Wi-Fi pairing over USB failed, until one succeeds.
pub fn last_failure() -> Option<String> {
    std::fs::read_to_string(failure_path()).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

static PAIRING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// One Wi-Fi pairing at a time: it runs beside the USB session, so a
/// reconnect must not start a second one (that would withdraw the phone's
/// question for the first).
pub struct PairingRun(());

impl PairingRun {
    pub fn begin() -> Option<Self> {
        use std::sync::atomic::Ordering;
        PAIRING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).ok().map(|_| Self(()))
    }

    /// Remember the outcome, so the "connect by USB" page can say why
    /// Wi-Fi still is not available.
    pub fn finish(self, failure: Option<String>) {
        let _ = match failure {
            None => std::fs::remove_file(failure_path()),
            Some(e) => std::fs::create_dir_all(store_dir()).and_then(|_| std::fs::write(failure_path(), e)),
        };
    }
}

impl Drop for PairingRun {
    fn drop(&mut self) {
        PAIRING.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// Budget for everything except the user's answer on the phone.
pub const PAIR_QUICK: Duration = Duration::from_secs(8);
/// How long the phone's "allow this computer" question may stay open.
pub const PAIR_CONSENT: Duration = Duration::from_secs(60);

/// Validate existing keys over trusted USB; pair only if missing or rejected.
/// This also repairs a stale record when the app starts with USB attached.
/// Newer iOS asks the user before a new pairing (`awaitingUserConsent`):
/// `on_consent` is called then, and the wait grows to [`PAIR_CONSENT`]
/// (cancelling earlier would withdraw the question from the phone).
pub async fn pair_over_usb(provider: &dyn IdeviceProvider, udid: &str, on_consent: impl FnOnce()) -> Result<()> {
    let consent = std::sync::Arc::new(tokio::sync::Notify::new());
    let work = pair_over_usb_steps(provider, udid, consent.clone());
    tokio::pin!(work);
    tokio::select! {
        result = &mut work => return result,
        _ = consent.notified() => tracing::info!("Wi-Fi pairing: the iPhone asks the user to allow this PC"),
        // Not an error yet: some iOS builds show the question without
        // telling us first, and cancelling now would withdraw it.
        _ = tokio::time::sleep(PAIR_QUICK) => tracing::info!(
            "Wi-Fi pairing: no answer within {} s; waiting up to {} s more (check the iPhone for a question)",
            PAIR_QUICK.as_secs(), PAIR_CONSENT.as_secs()
        ),
    }
    on_consent();
    match tokio::time::timeout(PAIR_CONSENT, work).await {
        Ok(result) => result,
        Err(_) => bail!(
            "the iPhone did not finish Wi-Fi pairing within {} s (did it ask to allow this computer?)",
            (PAIR_QUICK + PAIR_CONSENT).as_secs()
        ),
    }
}

async fn pair_over_usb_steps(provider: &dyn IdeviceProvider, udid: &str, consent: std::sync::Arc<tokio::sync::Notify>) -> Result<()> {
    let host = hostname();
    #[cfg(target_os = "linux")]
    let connect = crate::usb_linux::connect_service::<RemotePairingLockdownService>(provider);
    #[cfg(target_os = "linux")]
    let service = connect.await.context("remotepairingdeviced lockdown service")?;
    #[cfg(not(target_os = "linux"))]
    let service = RemotePairingLockdownService::connect(provider)
        .await
        .context("remotepairingdeviced lockdown service")?;
    tracing::info!("Wi-Fi pairing: remotepairingdeviced service open");
    let stream = service.idevice.get_socket().context("RemotePairing USB socket")?;
    let (socket, response) = Observed::new(idevice::remote_pairing::RpPairingSocket::new(stream));
    let socket = socket.notify_consent(consent).traced();
    let transcript = socket.transcript();
    let mut client = idevice::remote_pairing::RemotePairingClient::new(socket, &host);
    // A record without the phone's identity (made before Lumipane kept it)
    // can't be used over Wi-Fi: treat it as absent, so it is made again.
    let stored = tokio::fs::read(record_path(udid)).await.ok();
    let stored_identity = stored.as_deref().and_then(identity::read);
    if stored.is_some() && stored_identity.is_none() {
        tracing::info!("Wi-Fi pairing for {udid} predates phone verification: pairing again");
    }
    let existing = stored.as_deref().zip(stored_identity)
        .and_then(|(bytes, who)| RpPairingFile::from_bytes(bytes).ok().map(|record| (record, who)))
        .filter(|(record, _)| record.alt_irk().is_some());
    let mut record = existing.as_ref().map_or_else(|| RpPairingFile::generate(&host), |(record, _)| record.clone());
    let existing = existing.map(|(_, who)| who);
    let handshake = client.attempt_pair_verify().await.context("RemotePairing handshake over USB")?;
    // Flags only (booleans), e.g. allowsPinlessPairing: what the phone accepts.
    let options = handshake.as_dictionary().and_then(|d| d.get("deviceOptions")).and_then(|v| v.as_dictionary())
        .map(|d| d.iter().map(|(k, v)| format!("{k}={}", v.as_boolean().map_or("?".into(), |b| b.to_string()))).collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    tracing::info!(stored = existing.is_some(), options, "Wi-Fi pairing: handshake done");
    // Always pair-verify after a handshake that announced it
    // (`attemptPairVerify`), even with fresh keys that cannot pass: the phone
    // waits for it, and silently ignores a pair-setup sent in its place (seen
    // on iOS 27.3: no answer at all). idevice's own `connect` does the same.
    match client.validate_pairing(&mut record).await {
        Ok(()) => match existing {
            Some(who) => { remember(&record, who); accepted(&record); return Ok(()); }
            None => bail!("the iPhone accepted keys it has never seen"),
        },
        Err(_) if existing.is_none() || response.lock().unwrap().rejected() => {}
        Err(error) => return Err(pair_verify_error(&record, *response.lock().unwrap(), error))
            .context("RemotePairing pair-verify over USB"),
    }
    // Over USB the existing Trust covers consent and the device sends no PIN,
    // but SRP still needs one: idevice's own `remotepairing_lockdown` tool
    // uses "000000" for this promptless path (the code takes its first 6
    // bytes, so it must not be shorter).
    client
        .pair(&mut record, async || "000000".to_string())
        .await
        .context("RemotePairing pair-setup over USB")?;
    if record.alt_irk().is_none() {
        bail!("pairing completed without an altIRK, so Bonjour matching would be impossible");
    }
    // `encryption_key()` is the SRP session key right after `pair()`.
    let m6 = transcript.lock().unwrap().setup_m6.take();
    let Some(who) = m6.and_then(|m6| identity::from_setup_m6(&m6, client.encryption_key())) else {
        bail!("pairing completed without the iPhone's identity key, so Wi-Fi could not verify it");
    };
    let path = record_path(udid);
    let bytes = identity::write_into(&record.to_bytes(), &who).context("pairing record with the iPhone's identity")?;
    // Cancellation cannot interrupt a partial write/rename sequence.
    tokio::task::spawn_blocking(move || store::replace(&path, &bytes)).await??;
    remember(&record, who);
    accepted(&record);
    tracing::info!("Wi-Fi pairing record saved for {udid}");
    Ok(())
}

/// Find a paired phone on the local network. Returns its address, the
/// RemotePairing port, and which record matched.
#[cfg(not(target_os = "linux"))]
pub fn discover(paired: &[Paired], timeout: Duration) -> Result<Option<(IpAddr, u16, usize)>> {
    let mdns = mdns_sd::ServiceDaemon::new().context("start mDNS (is UDP 5353 blocked?)")?;
    let rx = mdns.browse(SERVICE_TYPE)?;
    let deadline = Instant::now() + timeout;
    let mut found = None;
    while found.is_none() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let Ok(ev) = rx.recv_timeout(left) else { break };
        let mdns_sd::ServiceEvent::ServiceResolved(svc) = ev else { continue };
        let (Some(identifier), Some(tag)) = (svc.get_property_val_str("identifier"), svc.get_property_val_str("authTag"))
        else {
            continue;
        };
        let Some(idx) = paired.iter().position(|p| {
            p.record.alt_irk().is_some_and(|irk| PeerDevice::validate_auth_tag(irk, identifier, tag))
        }) else {
            continue;
        };
        if let Some(ip) = svc.get_addresses_v4().into_iter().next() {
            found = Some((IpAddr::V4(ip), svc.get_port(), idx));
        }
    }
    let _ = mdns.stop_browse(SERVICE_TYPE);
    let _ = mdns.shutdown();
    Ok(found)
}

async fn tcp(addr: SocketAddr) -> Result<tokio::net::TcpStream> {
    #[cfg(target_os = "linux")]
    let s = linux::tcp(addr).await?;
    #[cfg(not(target_os = "linux"))]
    let s = tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect(addr))
        .await
        .map_err(|_| anyhow!("timed out connecting to {addr}"))??;
    s.set_nodelay(true)?;
    Ok(s)
}

/// Open the CoreDevice tunnel over Wi-Fi.
#[cfg(not(target_os = "linux"))]
pub async fn open_tunnel(ip: IpAddr, port: u16, record: &mut RpPairingFile) -> Result<Tunnel> {
    Ok(media_tunnel(open_service_tunnel(ip, port, record).await?))
}

fn media_tunnel((mut tunnel, transport): (Tunnel, crate::conn::TransportGuard)) -> Tunnel {
    transport.monitor_media();
    tunnel.transport = Some(transport);
    tunnel
}

#[cfg(not(target_os = "linux"))]
pub(crate) async fn open_service_tunnel(ip: IpAddr, port: u16, record: &mut RpPairingFile) -> Result<(Tunnel, crate::conn::TransportGuard)> {
    check_pairing(record)?;
    let who = expected_identity(record)?;
    let mut timings = Vec::new();
    let t = Instant::now();
    let stream: Box<dyn ReadWrite> = Box::new(tcp(SocketAddr::new(ip, port)).await?);
    let (socket, response) = Observed::new(RpPairingSocket::new(stream));
    let transcript = socket.transcript();
    let mut client = RemotePairingClient::new(socket, &hostname());
    client.attempt_pair_verify().await
        .map_err(|error| pair_verify_error(record, *response.lock().unwrap(), error))?;
    client
        .validate_pairing(record)
        .await
        .map_err(|error| pair_verify_error(record, *response.lock().unwrap(), error))?;
    // `encryption_key()` is now the X25519 shared secret of this exchange.
    prove_identity(&transcript, client.encryption_key(), &who, &ip)?;
    accepted(record);
    timings.push(("pair-verify over Wi-Fi", ms(t)));

    let t = Instant::now();
    let listener = client.create_tcp_listener().await.context("createListener")?;
    let key = client.encryption_key().to_vec();
    let tls = tcp(SocketAddr::new(ip, listener)).await?;
    let tunnel = connect_tls_psk_tunnel_native(tls, &key).await.context("TLS-PSK tunnel")?;
    timings.push(("TLS-PSK CDTunnel handshake", ms(t)));

    let info = tunnel.info.clone();
    let our_ip: IpAddr = info.client_address.parse()?;
    let their_ip: IpAddr = info.server_address.parse()?;
    let mtu = info.mtu;
    let stream: Box<dyn ReadWrite> = Box::new(tunnel.into_inner());
    open_transport(stream, our_ip, their_ip, mtu, info.server_rsd_port, timings).await
}

async fn open_transport(
    stream: Box<dyn ReadWrite>, our_ip: IpAddr, their_ip: IpAddr, mtu: u16,
    rsd_port: u16, mut timings: Vec<(&'static str, f64)>,
) -> Result<(Tunnel, crate::conn::TransportGuard)> {
    let (stream, transport) = crate::service_transport::interruptible(stream);
    let mut adapter = idevice::tcp::adapter::Adapter::new(Box::new(stream), our_ip, their_ip);
    adapter.set_mss((mtu as usize).saturating_sub(60));
    let mut adapter = adapter.to_async_handle();
    let mut guard = crate::conn::TunnelGuard::new(&adapter);

    let t = Instant::now();
    let rsd = adapter.connect(rsd_port).await.context("TCP connect to RSD over the Wi-Fi tunnel")?;
    let handshake = RsdHandshake::new(rsd).await.context("RSD handshake")?;
    timings.push(("RSD connect + handshake", ms(t)));

    guard.disarm();
    Ok((Tunnel {
        host_ip: adapter.host_ip().to_string(),
        device_ip: adapter.peer_ip().to_string(),
        adapter,
        handshake,
        mtu,
        timings,
        transport: None,
    }, transport))
}

fn ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[test]
    fn quarantine_is_scoped_to_the_record_identity_and_keys() {
        let record = RpPairingFile::generate("quarantine-test");
        let replacement = RpPairingFile::generate("quarantine-test");
        assert_eq!(record.identifier(), replacement.identifier());
        let other = RpPairingFile::generate("another-phone-test");
        let mut rejected = RejectedRecords::default();
        rejected.reject(&record);
        rejected.reject(&record.clone());
        assert_eq!(rejected.0.len(), 1);
        assert!(rejected.contains(&record.clone()));
        assert!(!rejected.contains(&replacement));
        assert!(!rejected.contains(&other));
        rejected.reject(&replacement);
        // USB validation can accept the original keys without clearing a
        // rejection of another record with the same hostname-derived ID.
        rejected.accept(&record);
        assert!(!rejected.contains(&record));
        assert!(rejected.contains(&replacement));
    }

    #[tokio::test]
    async fn protocol_rejection_blocks_reuse_and_survives_setup_context() {
        let record = RpPairingFile::generate("protocol-rejection-test");
        let error = pair_verify_error(&record, Response { stage: verify::Stage::Identity, code: Some(2), retry: None }, idevice::remote_pairing::errors::RemotePairingError::PairVerifyFailed.into());
        assert!(rejected(&record));
        assert!(check_pairing(&record.clone()).is_err());
        assert!(error.chain().any(|cause| cause.is::<idevice::IdeviceError>()));
        let error = crate::setup::step("Wi-Fi tunnel", Duration::from_secs(1), async {
            Err::<(), _>(error.context("tunnel setup"))
        }).await.unwrap_err();
        assert_eq!(crate::setup::summary(&error), PAIRING_REJECTED);
        assert_eq!(crate::setup::summary(&PairingRejected::waiting().into()), PAIRING_REJECTED);
        // USB pair-setup generates fresh keys, even for the same host ID.
        let replacement = RpPairingFile::generate("protocol-rejection-test");
        assert!(check_pairing(&replacement).is_ok());
    }

    #[test]
    fn temporary_and_unclassified_errors_do_not_quarantine_keys() {
        for error in [
            idevice::IdeviceError::Timeout,
            idevice::IdeviceError::Socket(std::io::Error::from(std::io::ErrorKind::ConnectionReset)),
            idevice::IdeviceError::Socket(std::io::Error::from(std::io::ErrorKind::UnexpectedEof)),
            idevice::IdeviceError::UnexpectedResponse("Pair verify failed".into()),
            idevice::remote_pairing::errors::RemotePairingError::MalformedTlv.into(),
        ] {
            let record = RpPairingFile::generate("transient-test");
            let error = pair_verify_error(&record, Response::default(), error);
            assert!(!error.is::<PairingRejected>());
            assert!(!rejected(&record));
            assert!(check_pairing(&record).is_ok());
            assert_ne!(crate::setup::summary(&error), PAIRING_REJECTED);
        }
    }

    #[test]
    fn ambiguous_rejections_expire_and_backoff_grows_with_a_bound() {
        let now = Instant::now();
        let record = RpPairingFile::generate("retry-test");
        let replacement = RpPairingFile::generate("retry-test");
        let mut retries = RetryRecords::default();
        let mut at = now;
        for seconds in [30, 60, 120, 240, 300, 300] {
            retries.defer(&record, Response::default(), at);
            assert!(retries.waiting(&record, at));
            assert!(!retries.waiting(&replacement, at));
            at += Duration::from_secs(seconds);
            assert!(!retries.waiting(&record, at));
        }
        retries.defer(&record, Response { retry: Some(Duration::from_secs(900)), ..Response::default() }, at);
        assert!(retries.waiting(&record, at + Duration::from_secs(899)));
        assert!(!retries.waiting(&record, at + Duration::from_secs(900)));
        retries.accept(&record);
        assert!(!retries.waiting(&record, at));
    }

    #[test]
    fn early_backoff_and_opaque_rejections_never_quarantine() {
        for response in [
            Response { stage: verify::Stage::KeyExchange, code: Some(2), retry: None },
            Response { stage: verify::Stage::Identity, code: Some(3), retry: Some(Duration::from_secs(120)) },
            Response { stage: verify::Stage::Identity, code: None, retry: None },
            Response { stage: verify::Stage::Identity, code: Some(99), retry: None },
        ] {
            let record = RpPairingFile::generate("ambiguous-test");
            let error = pair_verify_error(&record, response, idevice::remote_pairing::errors::RemotePairingError::PairVerifyFailed.into());
            assert!(!rejected(&record));
            assert!(deferred(&record));
            assert_eq!(crate::setup::summary(&error), PAIRING_DEFERRED);
        }
    }

    #[tokio::test]
    async fn cancelled_wifi_setup_interrupts_stalled_rsd_syn() {
        let (stream, mut peer) = tokio::io::duplex(4096);
        let setup = async {
            crate::setup::step("Wi-Fi tunnel", Duration::from_millis(100), open_transport(
                Box::new(stream), "fd00::1".parse().unwrap(), "fd00::2".parse().unwrap(), 1280, 12345, Vec::new(),
            )).await
        };
        let task = tokio::spawn(setup);
        tokio::time::timeout(Duration::from_secs(1), peer.read_exact(&mut [0; 60])).await.unwrap().unwrap();
        assert!(task.await.unwrap().is_err());
        tokio::time::timeout(Duration::from_secs(1), peer.read_to_end(&mut Vec::new())).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn displayservice_timeout_drops_media_transport_during_syn() {
        for _ in 0..3 {
            let (mut tunnel, mut peer) = crate::conn::tests::fake_media_tunnel();
            let transport = tunnel.transport.take().unwrap();
            let mut tunnel = media_tunnel((tunnel, transport));
            let adapter = tunnel.adapter.clone();
            let task = tokio::spawn(async move {
                crate::setup::step("displayservice TCP", Duration::from_millis(100),
                    tunnel.adapter.connect(12345)).await?;
                Ok::<_, anyhow::Error>(tunnel)
            });
            tokio::time::timeout(Duration::from_secs(1), peer.read_exact(&mut [0; 60])).await.unwrap().unwrap();
            let error = match task.await.unwrap() {
                Ok(_) => panic!("unanswered displayservice SYN connected"),
                Err(error) => error,
            };
            assert_eq!(crate::setup::summary(&error), "displayservice TCP timed out");
            tokio::time::timeout(Duration::from_secs(1), peer.read_to_end(&mut Vec::new())).await.unwrap().unwrap();
            // Retaining a handle must not retain either the task or its transport.
            assert!(tokio::time::timeout(Duration::from_secs(1), adapter.bind_udp(5000)).await.unwrap().is_err());
        }
    }
}
