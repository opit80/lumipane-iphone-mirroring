//! Observe pair-verify stage and error TLVs: idevice 0.1.68 otherwise
//! collapses both error responses to PairVerifyFailed. Also keeps the public
//! messages the phone's identity check needs (`Transcript`): public keys and
//! ciphertext only, never secret keys, and never logged.
use std::{future::Future, pin::Pin, sync::{Arc, Mutex}, time::Duration};

use idevice::{IdeviceError, remote_pairing::RpPairingSocketProvider};
use plist::Value;
use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Stage {
    #[default]
    Handshake,
    KeyExchange,
    Identity,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Response {
    pub stage: Stage,
    pub code: Option<u8>,
    pub retry: Option<Duration>,
}

impl Response {
    pub fn rejected(self) -> bool {
        // CoreUtils AUTHENTICATION / UNKNOWN_PEER after sending our identity.
        // All other codes (including BACKOFF), missing codes and early errors
        // remain retryable. An explicit retry delay always takes precedence.
        self.stage == Stage::Identity && matches!(self.code, Some(2 | 4)) && self.retry.is_none()
    }

    fn receive(&mut self, bytes: &[u8]) {
        self.code = None;
        self.retry = None;
        let mut rest = bytes;
        while let [kind, len, tail @ ..] = rest {
            let Some((data, next)) = tail.split_at_checked(*len as usize) else {
                self.code = None; self.retry = None; return;
            };
            match (*kind, data) {
                (7, [code]) if self.code.is_none() => self.code = Some(*code),
                (8, data) if self.retry.is_none() && !data.is_empty() && data.len() <= 4 => {
                    let mut seconds = [0; 4];
                    seconds[..data.len()].copy_from_slice(data);
                    self.retry = Some(Duration::from_secs(u32::from_le_bytes(seconds).into()));
                }
                // Malformed/duplicate error fields must never quarantine keys.
                (7 | 8, _) => { self.code = None; self.retry = None; return; }
                _ => {}
            }
            rest = next;
        }
        if !rest.is_empty() { self.code = None; self.retry = None; }
    }
}

/// The messages `identity.rs` checks (TLV8 bytes as sent or received):
/// pair-verify M1 (our X25519 key) and M2 (the phone's key and signed
/// part), and pair-setup M6 (the phone's identity, encrypted).
#[derive(Default)]
pub(super) struct Transcript {
    pub verify_m1: Option<Vec<u8>>,
    pub verify_m2: Option<Vec<u8>>,
    pub setup_m6: Option<Vec<u8>>,
    /// The last message sent was pair-verify (not pair-setup).
    verifying: bool,
}

impl std::fmt::Debug for Transcript {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Transcript(..)")
    }
}

impl Transcript {
    fn sent(&mut self, verify: bool, new_session: bool, bytes: Option<Vec<u8>>) {
        self.verifying = verify;
        if verify && new_session {
            self.verify_m1 = bytes;
            self.verify_m2 = None;
        }
    }

    fn received(&mut self, bytes: &[u8]) {
        match super::identity::tlv(bytes, 0x06).as_deref() {
            Some([2]) if self.verifying => self.verify_m2 = Some(bytes.to_vec()),
            Some([6]) if !self.verifying => self.setup_m6 = Some(bytes.to_vec()),
            _ => {}
        }
    }
}

#[derive(Debug)]
pub(super) struct Observed<R> {
    inner: R,
    response: Arc<Mutex<Response>>,
    transcript: Arc<Mutex<Transcript>>,
    consent: Arc<tokio::sync::Notify>,
    traced: bool,
}

impl<R> Observed<R> {
    pub fn new(inner: R) -> (Self, Arc<Mutex<Response>>) {
        let response = Arc::new(Mutex::new(Response::default()));
        let transcript = Arc::default();
        (Self { inner, response: response.clone(), transcript, consent: Arc::default(), traced: false }, response)
    }

    /// The messages of this connection's pairing, for the identity check.
    pub fn transcript(&self) -> Arc<Mutex<Transcript>> {
        self.transcript.clone()
    }

    /// Signal `consent` when the phone answers pair-setup with
    /// `awaitingUserConsent`: it now waits for the user to allow this PC.
    pub fn notify_consent(mut self, consent: Arc<tokio::sync::Notify>) -> Self {
        self.consent = consent;
        self
    }

    /// Log the shape (key names only) of every message, to see where a
    /// pairing stops. Never logs values: they carry key material.
    pub fn traced(mut self) -> Self {
        self.traced = true;
        self
    }
}

/// `event/pairingData/kind=setupManualPairing`: the path of first keys,
/// without the `_0` wrappers, down to a message kind.
fn shape(value: &Value) -> String {
    let mut out = Vec::new();
    let mut v = value;
    for _ in 0..8 {
        let Some(d) = v.as_dictionary() else { break };
        if let Some(kind) = d.get("kind").and_then(Value::as_string) {
            out.push(format!("kind={kind}"));
            break;
        }
        let Some((key, next)) = d.iter().next() else { break };
        if !key.starts_with('_') {
            out.push(key.clone());
        }
        v = next;
    }
    out.join("/")
}

fn pairing_data(value: &Value) -> Option<&Value> {
    ["event", "_0", "pairingData", "_0"].into_iter()
        .try_fold(value, |v, key| v.as_dictionary()?.get(key))
}

fn awaiting_consent(value: &Value) -> bool {
    ["event", "_0", "awaitingUserConsent"].into_iter()
        .try_fold(value, |v, key| v.as_dictionary()?.get(key))
        .is_some()
}

impl<R: RpPairingSocketProvider + Send> RpPairingSocketProvider for Observed<R> {
    fn send_plain(&mut self, value: impl Serialize, seq: usize)
        -> Pin<Box<dyn Future<Output = Result<(), IdeviceError>> + Send + '_>>
    {
        let value = match plist::to_value(&value) {
            Ok(value) => value,
            Err(error) => return Box::pin(async move { Err(error.into()) }),
        };
        let stage = pairing_data(&value).and_then(Value::as_dictionary).and_then(|data| {
            if data.get("kind")?.as_string()? != "verifyManualPairing" { return None; }
            match data.get("startNewSession").and_then(Value::as_boolean) {
                Some(true) => Some(Stage::KeyExchange),
                Some(false) => Some(Stage::Identity),
                None => None,
            }
        });
        let sent = pairing_data(&value).and_then(Value::as_dictionary).and_then(|data| {
            let verify = data.get("kind")?.as_string()? == "verifyManualPairing";
            let new_session = data.get("startNewSession").and_then(Value::as_boolean) == Some(true);
            Some((verify, new_session, data.get("data").cloned().and_then(R::deserialize_bytes)))
        });
        if self.traced {
            tracing::info!(message = %shape(&value), "Wi-Fi pairing: sent");
        }
        let response = self.response.clone();
        let transcript = self.transcript.clone();
        let send = self.inner.send_plain(value, seq);
        Box::pin(async move {
            send.await?;
            if let Some(stage) = stage { *response.lock().unwrap() = Response { stage, ..Response::default() }; }
            if let Some((verify, new_session, bytes)) = sent { transcript.lock().unwrap().sent(verify, new_session, bytes); }
            Ok(())
        })
    }

    fn recv_plain(&mut self)
        -> Pin<Box<dyn Future<Output = Result<Value, IdeviceError>> + Send + '_>>
    {
        Box::pin(async move {
            let value = self.inner.recv_plain().await?;
            if self.traced {
                tracing::info!(message = %shape(&value), "Wi-Fi pairing: received");
            }
            if awaiting_consent(&value) {
                self.consent.notify_one();
            }
            if let Some(data) = pairing_data(&value).and_then(Value::as_dictionary)
                .and_then(|d| d.get("data")).cloned().and_then(R::deserialize_bytes)
            {
                self.response.lock().unwrap().receive(&data);
                self.transcript.lock().unwrap().received(&data);
            }
            Ok(value)
        })
    }

    fn send_encrypted(&mut self, ciphertext: Vec<u8>, seq: usize)
        -> Pin<Box<dyn Future<Output = Result<(), IdeviceError>> + Send + '_>>
    { self.inner.send_encrypted(ciphertext, seq) }

    fn serialize_bytes(bytes: &[u8]) -> Value { R::serialize_bytes(bytes) }
    fn deserialize_bytes(value: Value) -> Option<Vec<u8>> { R::deserialize_bytes(value) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use idevice::remote_pairing::{RemotePairingClient, RpPairingFile};

    #[derive(Debug)]
    struct Scripted(VecDeque<Value>);
    impl RpPairingSocketProvider for Scripted {
        fn send_plain(&mut self, _: impl Serialize, _: usize)
            -> Pin<Box<dyn Future<Output = Result<(), IdeviceError>> + Send + '_>>
        { Box::pin(async { Ok(()) }) }
        fn recv_plain(&mut self)
            -> Pin<Box<dyn Future<Output = Result<Value, IdeviceError>> + Send + '_>>
        { Box::pin(async { self.0.pop_front().ok_or(IdeviceError::Timeout) }) }
        fn send_encrypted(&mut self, _: Vec<u8>, _: usize)
            -> Pin<Box<dyn Future<Output = Result<(), IdeviceError>> + Send + '_>>
        { panic!("verify must not send encrypted channel requests") }
        fn serialize_bytes(bytes: &[u8]) -> Value { Value::Data(bytes.to_vec()) }
        fn deserialize_bytes(value: Value) -> Option<Vec<u8>> { value.into_data() }
    }

    fn reply(bytes: &[u8]) -> Value {
        let mut value = Value::Data(bytes.to_vec());
        for key in ["data", "_0", "pairingData", "_0", "event"] {
            let mut dict = plist::Dictionary::new();
            dict.insert(key.into(), value);
            value = Value::Dictionary(dict);
        }
        value
    }

    #[tokio::test]
    async fn real_idevice_verify_distinguishes_pre_identity_auth_from_final_auth_and_backoff() {
        for (identity, code, retry) in [(false, 2, None), (true, 2, None), (true, 4, None), (true, 3, Some(600u32))] {
            let mut replies = VecDeque::new();
            if identity {
                // X25519 base point, sufficient for idevice to send M3 with
                // our signed identity. No real phone or provider calls.
                let mut key = vec![6, 1, 2, 3, 32, 9];
                key.extend_from_slice(&[0; 31]);
                replies.push_back(reply(&key));
            }
            let mut error = vec![6, 1, if identity { 4 } else { 2 }, 7, 1, code];
            if let Some(seconds) = retry { error.extend_from_slice(&[8, 4]); error.extend_from_slice(&seconds.to_le_bytes()); }
            replies.push_back(reply(&error));
            let (socket, response) = Observed::new(Scripted(replies));
            let mut client = RemotePairingClient::new(socket, "scripted-test");
            let mut record = RpPairingFile::generate("scripted-test");
            let error = client.validate_pairing(&mut record).await.unwrap_err();
            assert!(super::super::verify_rejected(&error));
            let response = *response.lock().unwrap();
            assert_eq!(response.stage, if identity { Stage::Identity } else { Stage::KeyExchange });
            assert_eq!(response.code, Some(code));
            assert_eq!(response.retry, retry.map(|s| Duration::from_secs(s.into())));
            assert_eq!(response.rejected(), identity && retry.is_none());
        }
    }

    #[tokio::test]
    async fn an_impostor_passes_idevice_verify_but_not_the_identity_check() {
        use super::super::identity::{self, tests::{PHONE_ID, identity, phone}};
        // All idevice 0.1.68 needs: an X25519 key without the signed part,
        // then an M4 without an error.
        let mut m2 = vec![6, 1, 2, 3, 32, 9];
        m2.extend_from_slice(&[0; 31]);
        let (socket, _) = Observed::new(Scripted(VecDeque::from([reply(&m2), reply(&[6, 1, 4])])));
        let transcript = socket.transcript();
        let mut client = RemotePairingClient::new(socket, "scripted-test");
        let mut record = RpPairingFile::generate("scripted-test");
        client.validate_pairing(&mut record).await.expect("idevice alone accepts the impostor");
        let (m1, seen) = {
            let t = transcript.lock().unwrap();
            (t.verify_m1.clone().expect("M1 kept"), t.verify_m2.clone().expect("M2 kept"))
        };
        assert_eq!(seen, m2);
        assert_eq!(identity::tlv(&m1, 3).map(|k| k.len()), Some(32));
        assert!(!identity::verify_m2(&m1, &seen, client.encryption_key(), &identity(&phone(), PHONE_ID)));
    }

    #[test]
    fn the_transcript_keeps_verify_m2_and_setup_m6_only() {
        let mut t = Transcript::default();
        t.sent(true, true, Some(vec![6, 1, 1]));
        t.received(&[6, 1, 2, 5, 1, 0]);
        assert_eq!(t.verify_m2.as_deref(), Some(&[6, 1, 2, 5, 1, 0][..]));
        // Pair-setup M2 (SRP salt and key) is not a pair-verify M2.
        t.sent(false, true, Some(vec![6, 1, 1]));
        t.received(&[6, 1, 2, 2, 1, 0]);
        assert_eq!(t.verify_m2.as_deref(), Some(&[6, 1, 2, 5, 1, 0][..]));
        t.received(&[5, 1, 0, 6, 1, 6]);
        assert_eq!(t.setup_m6.as_deref(), Some(&[5, 1, 0, 6, 1, 6][..]));
        // A new pair-verify starts over.
        t.sent(true, true, Some(vec![6, 1, 1, 3, 1, 0]));
        assert_eq!(t.verify_m2, None);
        assert_eq!(t.verify_m1.as_deref(), Some(&[6, 1, 1, 3, 1, 0][..]));
    }

    #[tokio::test]
    async fn pair_setup_reports_when_the_phone_waits_for_the_user() {
        let mut consent = plist::Dictionary::new();
        consent.insert("awaitingUserConsent".into(), Value::Dictionary(plist::Dictionary::new()));
        let mut event = plist::Dictionary::new();
        event.insert("_0".into(), Value::Dictionary(consent));
        let mut reply = plist::Dictionary::new();
        reply.insert("event".into(), Value::Dictionary(event));
        let notify = Arc::new(tokio::sync::Notify::new());
        let (socket, _) = Observed::new(Scripted(VecDeque::from([Value::Dictionary(reply)])));
        let mut client = RemotePairingClient::new(socket.notify_consent(notify.clone()), "scripted-test");
        let mut record = RpPairingFile::generate("scripted-test");
        // The script ends where the user would answer on the phone.
        assert!(client.pair(&mut record, async || "000000".to_string()).await.is_err());
        tokio::time::timeout(Duration::from_millis(100), notify.notified()).await.expect("consent signalled");
    }

    #[test]
    fn malformed_or_ambiguous_tlvs_never_prove_identity_rejection() {
        for bytes in [vec![7, 1, 2, 8, 4, 1], vec![7, 1, 2, 7, 1, 4], vec![7, 1, 2, 8, 0], vec![7, 1, 2, 0], vec![7, 0]] {
            let mut response = Response { stage: Stage::Identity, ..Response::default() };
            response.receive(&bytes);
            assert!(!response.rejected());
        }
        let mut response = Response { stage: Stage::Identity, ..Response::default() };
        response.receive(&[7, 1, 2, 8, 1, 30]);
        assert!(!response.rejected());
        assert_eq!(response.retry, Some(Duration::from_secs(30)));
    }
}
