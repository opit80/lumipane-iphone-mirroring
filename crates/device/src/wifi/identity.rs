//! The iPhone's long-term identity, and the check that the peer of a Wi-Fi
//! pair-verify holds it.
//!
//! RemotePairing follows HomeKit: pair-setup M6 carries the phone's
//! identifier and Ed25519 key, and pair-verify M2's encrypted part
//! (`PV-Msg02`) holds its identifier and a signature over
//! *device X25519 ‖ identifier ‖ host X25519*. idevice 0.1.68 ignores both,
//! so anything on the network that replays the phone's Bonjour `authTag`
//! could finish pair-verify and receive the clipboard and keystrokes.
//!
//! Adapted from upstream 6badfa0, which patches a vendored idevice. Here it
//! runs on what idevice exposes: the messages `Observed` sees, and
//! `encryption_key()` (the SRP session key right after `pair()`, the X25519
//! shared secret after `validate_pairing()`). So the check comes after M4,
//! but still before `createListener`: nothing of the user's is sent first.
//!
//! The identity is stored in the pairing record under upstream's key names,
//! so the files stay compatible. Never logs any of it.

use chacha20poly1305::{
    ChaCha20Poly1305, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use hkdf::Hkdf;
use sha2::Sha512;

const IDENTIFIER: u8 = 0x01;
const PUBLIC_KEY: u8 = 0x03;
const ENCRYPTED: u8 = 0x05;
const SIGNATURE: u8 = 0x0a;

const KEY_ID: &str = "device_identifier";
const KEY_PUBLIC: &str = "device_public_key";

/// The phone's pairing identifier and Ed25519 public key, from pair-setup.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct DeviceIdentity {
    pub id: String,
    pub key: [u8; 32],
}

impl std::fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DeviceIdentity(..)")
    }
}

/// The data of every TLV8 entry of `kind`, joined (values over 255 bytes are
/// split into consecutive entries). None when malformed or absent.
pub(super) fn tlv(bytes: &[u8], kind: u8) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut found = false;
    let mut rest = bytes;
    while let [k, len, tail @ ..] = rest {
        let (data, next) = tail.split_at_checked(*len as usize)?;
        if *k == kind {
            out.extend_from_slice(data);
            found = true;
        }
        rest = next;
    }
    (rest.is_empty() && found).then_some(out)
}

fn cipher(secret: &[u8], salt: &[u8], info: &[u8]) -> ChaCha20Poly1305 {
    let mut okm = [0u8; 32];
    Hkdf::<Sha512>::new(Some(salt), secret).expand(info, &mut okm).expect("32 bytes is a valid HKDF-SHA512 length");
    ChaCha20Poly1305::new(chacha20poly1305::Key::from_slice(&okm))
}

fn nonce(tag: &[u8; 8]) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[4..].copy_from_slice(tag);
    n
}

fn open(cipher: &ChaCha20Poly1305, tag: &[u8; 8], msg: &[u8]) -> Option<Vec<u8>> {
    cipher.decrypt(Nonce::from_slice(&nonce(tag)), Payload { msg, aad: b"" }).ok()
}

/// The phone's identity from pair-setup M6 (TLV bytes as received) and the
/// SRP session key (`encryption_key()` right after `pair()`).
pub(crate) fn from_setup_m6(m6: &[u8], srp_key: &[u8]) -> Option<DeviceIdentity> {
    let c = cipher(srp_key, b"Pair-Setup-Encrypt-Salt", b"Pair-Setup-Encrypt-Info");
    let plain = open(&c, b"PS-Msg06", &tlv(m6, ENCRYPTED)?)?;
    let id = String::from_utf8(tlv(&plain, IDENTIFIER)?).ok().filter(|id| !id.is_empty())?;
    let key = <[u8; 32]>::try_from(tlv(&plain, PUBLIC_KEY)?).ok()?;
    VerifyingKey::from_bytes(&key).ok()?;
    Some(DeviceIdentity { id, key })
}

/// Whether the peer of a pair-verify is the phone `who`. `m1`: the M1 we
/// sent, `m2`: the answer, `shared`: `encryption_key()` after
/// `validate_pairing()`. Anything missing or malformed is a failure.
pub(crate) fn verify_m2(m1: &[u8], m2: &[u8], shared: &[u8], who: &DeviceIdentity) -> bool {
    let check = || -> Option<bool> {
        let host_x = tlv(m1, PUBLIC_KEY).filter(|k| k.len() == 32)?;
        let device_x = tlv(m2, PUBLIC_KEY).filter(|k| k.len() == 32)?;
        let c = cipher(shared, b"Pair-Verify-Encrypt-Salt", b"Pair-Verify-Encrypt-Info");
        let plain = open(&c, b"PV-Msg02", &tlv(m2, ENCRYPTED)?)?;
        let id = tlv(&plain, IDENTIFIER)?;
        let signature = Signature::from_slice(&tlv(&plain, SIGNATURE)?).ok()?;
        if id != who.id.as_bytes() {
            return Some(false);
        }
        let mut signed = device_x;
        signed.extend_from_slice(&id);
        signed.extend_from_slice(&host_x);
        Some(VerifyingKey::from_bytes(&who.key).ok()?.verify(&signed, &signature).is_ok())
    };
    check() == Some(true)
}

/// The pairing record (`RpPairingFile::to_bytes()`) with the phone's
/// identity added. idevice 0.1.68 ignores the extra keys when reading.
pub(crate) fn write_into(record: &[u8], who: &DeviceIdentity) -> Result<Vec<u8>, plist::Error> {
    let mut dict: plist::Dictionary = plist::from_bytes(record)?;
    dict.insert(KEY_ID.into(), plist::Value::String(who.id.clone()));
    dict.insert(KEY_PUBLIC.into(), plist::Value::Data(who.key.to_vec()));
    let mut out = Vec::new();
    plist::to_writer_xml(&mut out, &dict)?;
    Ok(out)
}

/// The phone's identity stored in a pairing record file's bytes; None for
/// records made before Lumipane kept it.
pub(crate) fn read(record: &[u8]) -> Option<DeviceIdentity> {
    let dict: plist::Dictionary = plist::from_bytes(record).ok()?;
    let id = dict.get(KEY_ID)?.as_string().filter(|id| !id.is_empty())?.to_string();
    let key = <[u8; 32]>::try_from(dict.get(KEY_PUBLIC)?.as_data()?).ok()?;
    VerifyingKey::from_bytes(&key).ok()?;
    Some(DeviceIdentity { id, key })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use idevice::remote_pairing::RpPairingFile;
    use x25519_dalek::{X25519_BASEPOINT_BYTES, x25519};

    pub(crate) const PHONE_ID: &str = "8A1C2B3D-0000-4000-8000-000000000001";

    pub(crate) fn phone() -> SigningKey {
        SigningKey::from_bytes(&[7; 32])
    }

    pub(crate) fn identity(key: &SigningKey, id: &str) -> DeviceIdentity {
        DeviceIdentity { id: id.into(), key: key.verifying_key().to_bytes() }
    }

    fn entry(kind: u8, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for chunk in data.chunks(255) {
            out.extend_from_slice(&[kind, chunk.len() as u8]);
            out.extend_from_slice(chunk);
        }
        out
    }

    fn seal(secret: &[u8], salt: &[u8], info: &[u8], tag: &[u8; 8], msg: &[u8]) -> Vec<u8> {
        cipher(secret, salt, info).encrypt(Nonce::from_slice(&nonce(tag)), Payload { msg, aad: b"" }).unwrap()
    }

    /// Our M1, the phone's M2 (signed by `key` as `id`), and the shared secret.
    fn exchange(key: &SigningKey, id: &str, with_encrypted: bool) -> (Vec<u8>, Vec<u8>, [u8; 32]) {
        let (host_secret, device_secret) = ([0x11; 32], [0x22; 32]);
        let host_x = x25519(host_secret, X25519_BASEPOINT_BYTES);
        let device_x = x25519(device_secret, X25519_BASEPOINT_BYTES);
        let shared = x25519(host_secret, device_x);
        let mut signed = device_x.to_vec();
        signed.extend_from_slice(id.as_bytes());
        signed.extend_from_slice(&host_x);
        let mut inner = entry(IDENTIFIER, id.as_bytes());
        inner.extend(entry(SIGNATURE, &key.sign(&signed).to_bytes()));
        let mut m1 = entry(0x06, &[1]);
        m1.extend(entry(PUBLIC_KEY, &host_x));
        let mut m2 = entry(0x06, &[2]);
        m2.extend(entry(PUBLIC_KEY, &device_x));
        if with_encrypted {
            let sealed = seal(&shared, b"Pair-Verify-Encrypt-Salt", b"Pair-Verify-Encrypt-Info", b"PV-Msg02", &inner);
            m2.extend(entry(ENCRYPTED, &sealed));
        }
        (m1, m2, shared)
    }

    #[test]
    fn only_the_paired_phone_verifies() {
        let who = identity(&phone(), PHONE_ID);
        let (m1, m2, shared) = exchange(&phone(), PHONE_ID, true);
        assert!(verify_m2(&m1, &m2, &shared, &who));
        // Another key: refused.
        let (m1, m2, shared) = exchange(&SigningKey::from_bytes(&[9; 32]), PHONE_ID, true);
        assert!(!verify_m2(&m1, &m2, &shared, &who));
        // The phone's key, another identifier: refused.
        let (m1, m2, shared) = exchange(&phone(), "another-id", true);
        assert!(!verify_m2(&m1, &m2, &shared, &who));
        // No encrypted part (what an impostor needn't send): refused.
        let (m1, m2, shared) = exchange(&phone(), PHONE_ID, false);
        assert!(!verify_m2(&m1, &m2, &shared, &who));
        // A different session secret (a relay that lacks it): refused.
        let (m1, m2, _) = exchange(&phone(), PHONE_ID, true);
        assert!(!verify_m2(&m1, &m2, &[0x33; 32], &who));
        // Truncated messages: refused, no panic.
        let (m1, m2, shared) = exchange(&phone(), PHONE_ID, true);
        assert!(!verify_m2(&m1, &m2[..m2.len() - 1], &shared, &who));
        assert!(!verify_m2(&m1[..3], &m2, &shared, &who));
    }

    #[test]
    fn the_identity_comes_from_setup_m6() {
        let srp = [0x44; 64];
        let mut inner = entry(IDENTIFIER, PHONE_ID.as_bytes());
        inner.extend(entry(PUBLIC_KEY, &phone().verifying_key().to_bytes()));
        inner.extend(entry(SIGNATURE, &[0; 64]));
        // Long enough to be split into several TLV entries, as the phone does.
        inner.extend(entry(0x11, &[0x55; 300]));
        let sealed = seal(&srp, b"Pair-Setup-Encrypt-Salt", b"Pair-Setup-Encrypt-Info", b"PS-Msg06", &inner);
        let mut m6 = entry(ENCRYPTED, &sealed);
        m6.extend(entry(0x06, &[6]));
        assert_eq!(from_setup_m6(&m6, &srp), Some(identity(&phone(), PHONE_ID)));
        assert_eq!(from_setup_m6(&m6, &[0x45; 64]), None);
        assert_eq!(from_setup_m6(&entry(0x06, &[6]), &srp), None);
    }

    #[test]
    fn the_identity_survives_in_the_record() {
        let record = RpPairingFile::generate("identity-test");
        let who = identity(&phone(), PHONE_ID);
        let bytes = write_into(&record.to_bytes(), &who).unwrap();
        assert_eq!(read(&bytes), Some(who));
        // idevice still reads the record, keys and all.
        let back = RpPairingFile::from_bytes(&bytes).unwrap();
        assert_eq!(back.identifier(), record.identifier());
        assert_eq!(back.public_key_bytes(), record.public_key_bytes());
        // A record from before has none.
        assert_eq!(read(&record.to_bytes()), None);
        assert_eq!(read(b"not a plist"), None);
    }

    #[test]
    fn tlv_fragments_join_and_malformed_input_is_refused() {
        let long = [0xab; 300];
        let mut bytes = entry(0x06, &[2]);
        bytes.extend(entry(ENCRYPTED, &long));
        assert_eq!(tlv(&bytes, ENCRYPTED).as_deref(), Some(&long[..]));
        assert_eq!(tlv(&bytes, SIGNATURE), None);
        assert_eq!(tlv(&bytes[..bytes.len() - 1], ENCRYPTED), None);
        assert_eq!(tlv(&[ENCRYPTED], ENCRYPTED), None);
    }
}
