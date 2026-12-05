//! Vendored pqseal v1: X-Wing (ML-KEM-768 + X25519), HKDF-SHA256, AES-256-GCM.
//! Envelope: "PQS" | 0x01 | enc (1120 B) | ct || tag.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use hkdf::Hkdf;
use sha2::Sha256;
use thiserror::Error;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const MAGIC: &[u8; 3] = b"PQS";
/// Envelope version byte written by [`seal`].
pub const VERSION: u8 = 0x01;
const SECRET_KEY_LEN: usize = 32;
const PUBLIC_KEY_LEN: usize = 1216;
const ENC_LEN: usize = 1120;
const HEADER_LEN: usize = 4;
const TAG_LEN: usize = 16;
const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;

/// Failure from sealing, opening or parsing a key.
#[derive(Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// Any failure to open an envelope.
    #[error("pqseal: open failed")]
    Open,
    /// A key has the wrong length or is invalid.
    #[error("pqseal: invalid key")]
    Key,
}

/// 32-byte X-Wing seed; zeroized on drop.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct SecretKey([u8; SECRET_KEY_LEN]);

/// 1216-byte X-Wing encapsulation key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicKey([u8; PUBLIC_KEY_LEN]);

impl SecretKey {
    /// Wraps a 32-byte seed.
    ///
    /// # Errors
    /// [`Error::Key`] if `bytes` is not 32 bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        let arr: [u8; SECRET_KEY_LEN] = bytes.try_into().map_err(|_| Error::Key)?;
        Ok(Self(arr))
    }
    /// The seed bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; SECRET_KEY_LEN] {
        &self.0
    }
    /// The matching public key.
    #[must_use]
    pub fn public_key(&self) -> PublicKey {
        PublicKey(kem::public_from_secret(&self.0))
    }
}

impl std::fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretKey(..)")
    }
}

impl PublicKey {
    /// Parses and validates a 1216-byte public key.
    ///
    /// # Errors
    /// [`Error::Key`] if `bytes` has the wrong length or is not a valid key.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        let arr: [u8; PUBLIC_KEY_LEN] = bytes.try_into().map_err(|_| Error::Key)?;
        if !kem::public_is_valid(&arr) {
            return Err(Error::Key);
        }
        Ok(Self(arr))
    }
    /// The key bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; PUBLIC_KEY_LEN] {
        &self.0
    }
}

/// Generates a fresh key pair.
#[must_use]
pub fn keygen() -> (SecretKey, PublicKey) {
    let (sk, pk) = kem::generate();
    (SecretKey(*sk), PublicKey(pk))
}

/// Seals `plaintext` to `to`, binding `aad`.
///
/// # Errors
/// [`Error::Key`] if the key is invalid or encryption fails.
pub fn seal(to: &PublicKey, plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>, Error> {
    let (enc, ss) = kem::encapsulate(&to.0)?;
    seal_with(&enc, &ss, plaintext, aad)
}

/// Opens an envelope sealed with the same `aad`.
///
/// # Errors
/// [`Error::Open`] for every failure.
pub fn open(sk: &SecretKey, envelope: &[u8], aad: &[u8]) -> Result<Vec<u8>, Error> {
    if envelope.len() < HEADER_LEN + ENC_LEN + TAG_LEN || detect(envelope) != Some(VERSION) {
        return Err(Error::Open);
    }
    let enc = &envelope[HEADER_LEN..HEADER_LEN + ENC_LEN];
    let ss = kem::decapsulate(&sk.0, enc).ok_or(Error::Open)?;
    let (key, nonce) = derive(&ss, enc);
    let cipher = Aes256Gcm::new_from_slice(&key[..]).map_err(|_| Error::Open)?;
    let full_aad = header_aad(aad);
    cipher
        .decrypt(
            Nonce::from_slice(&nonce[..]),
            Payload {
                msg: &envelope[HEADER_LEN + ENC_LEN..],
                aad: &full_aad,
            },
        )
        .map_err(|_| Error::Open)
}

/// Returns the version byte if `bytes` starts with the PQS magic.
#[must_use]
pub fn detect(bytes: &[u8]) -> Option<u8> {
    if bytes.len() >= HEADER_LEN && &bytes[..3] == MAGIC {
        Some(bytes[3])
    } else {
        None
    }
}

fn header() -> [u8; HEADER_LEN] {
    [MAGIC[0], MAGIC[1], MAGIC[2], VERSION]
}

fn header_aad(aad: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(HEADER_LEN + aad.len());
    v.extend_from_slice(&header());
    v.extend_from_slice(aad);
    v
}

fn derive(ss: &[u8; 32], enc: &[u8]) -> (Zeroizing<[u8; KEY_LEN]>, Zeroizing<[u8; NONCE_LEN]>) {
    let mut info = Vec::with_capacity(HEADER_LEN + ENC_LEN);
    info.extend_from_slice(&header());
    info.extend_from_slice(enc);
    let mut okm = Zeroizing::new([0u8; KEY_LEN + NONCE_LEN]);
    Hkdf::<Sha256>::new(None, ss)
        .expand(&info, &mut okm[..])
        .expect("44 bytes is within HKDF-SHA256 output limit");
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    let mut nonce = Zeroizing::new([0u8; NONCE_LEN]);
    key.copy_from_slice(&okm[..KEY_LEN]);
    nonce.copy_from_slice(&okm[KEY_LEN..]);
    (key, nonce)
}

fn seal_with(
    enc: &[u8; ENC_LEN],
    ss: &[u8; 32],
    plaintext: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>, Error> {
    let (key, nonce) = derive(ss, enc);
    let cipher = Aes256Gcm::new_from_slice(&key[..]).map_err(|_| Error::Key)?;
    let full_aad = header_aad(aad);
    let ct = cipher
        .encrypt(
            Nonce::from_slice(&nonce[..]),
            Payload {
                msg: plaintext,
                aad: &full_aad,
            },
        )
        .map_err(|_| Error::Key)?;
    let mut out = Vec::with_capacity(HEADER_LEN + ENC_LEN + ct.len());
    out.extend_from_slice(&header());
    out.extend_from_slice(enc);
    out.extend_from_slice(&ct);
    Ok(out)
}

mod kem {
    use super::{Error, ENC_LEN, PUBLIC_KEY_LEN, SECRET_KEY_LEN};
    use x_wing::{
        Ciphertext, DecapsulationKey, DecapsulationKeyRejectNonContrib, Decapsulator, Encapsulate,
        EncapsulationKey, Kem, KeyExport, TryDecapsulate, XWingKem,
    };
    use zeroize::{Zeroize, Zeroizing};

    pub(super) fn generate() -> (Zeroizing<[u8; SECRET_KEY_LEN]>, [u8; PUBLIC_KEY_LEN]) {
        let (dk, ek) = XWingKem::generate_keypair();
        let sk = Zeroizing::new(*dk.as_bytes());
        let mut pk = [0u8; PUBLIC_KEY_LEN];
        pk.copy_from_slice(&ek.to_bytes());
        (sk, pk)
    }

    pub(super) fn public_from_secret(sk: &[u8; SECRET_KEY_LEN]) -> [u8; PUBLIC_KEY_LEN] {
        let dk = DecapsulationKey::from(*sk);
        let mut pk = [0u8; PUBLIC_KEY_LEN];
        pk.copy_from_slice(&dk.encapsulation_key().to_bytes());
        pk
    }

    pub(super) fn public_is_valid(pk: &[u8; PUBLIC_KEY_LEN]) -> bool {
        EncapsulationKey::try_from(&pk[..]).is_ok()
    }

    pub(super) fn encapsulate(
        pk: &[u8; PUBLIC_KEY_LEN],
    ) -> Result<([u8; ENC_LEN], Zeroizing<[u8; 32]>), Error> {
        let ek = EncapsulationKey::try_from(&pk[..]).map_err(|_| Error::Key)?;
        let (ct, mut ss) = ek.encapsulate();
        Ok(export(&ct, &mut ss))
    }

    #[cfg(test)]
    pub(super) fn encapsulate_deterministic(
        pk: &[u8; PUBLIC_KEY_LEN],
        eseed: &[u8; 64],
    ) -> ([u8; ENC_LEN], Zeroizing<[u8; 32]>) {
        let ek = EncapsulationKey::try_from(&pk[..]).expect("valid pk");
        let (ct, mut ss) = ek.encapsulate_deterministic(&(*eseed).into());
        export(&ct, &mut ss)
    }

    pub(super) fn decapsulate(
        sk: &[u8; SECRET_KEY_LEN],
        enc: &[u8],
    ) -> Option<Zeroizing<[u8; 32]>> {
        let ct = Ciphertext::try_from(enc).ok()?;
        let dk = DecapsulationKeyRejectNonContrib::from(*sk);
        let mut ss = dk.try_decapsulate(&ct).ok()?;
        let out = Zeroizing::new(ss.0);
        ss.zeroize();
        Some(out)
    }

    fn export(ct: &Ciphertext, ss: &mut x_wing::SharedKey) -> ([u8; ENC_LEN], Zeroizing<[u8; 32]>) {
        let mut enc = [0u8; ENC_LEN];
        enc.copy_from_slice(ct);
        let out = Zeroizing::new(ss.0);
        ss.zeroize();
        (enc, out)
    }

    #[cfg(test)]
    mod kats {
        use super::*;
        use serde::Deserialize;

        #[derive(Deserialize)]
        struct Vector {
            seed: String,
            eseed: String,
            ss: String,
            sk: String,
            pk: String,
            ct: String,
        }

        #[test]
        fn xwing_draft06_vectors() {
            let vectors: Vec<Vector> =
                serde_json::from_str(include_str!("pqseal/xwing-draft06-vectors.json")).unwrap();
            assert_eq!(vectors.len(), 3);
            for v in vectors {
                let seed: [u8; 32] = hex::decode(&v.seed).unwrap().try_into().unwrap();
                assert_eq!(hex::encode(seed), v.sk);
                let pk = public_from_secret(&seed);
                assert_eq!(hex::encode(pk), v.pk);
                let eseed: [u8; 64] = hex::decode(&v.eseed).unwrap().try_into().unwrap();
                let (ct, ss) = encapsulate_deterministic(&pk, &eseed);
                assert_eq!(hex::encode(ct), v.ct);
                assert_eq!(hex::encode(*ss), v.ss);
                let ss2 = decapsulate(&seed, &ct).unwrap();
                assert_eq!(hex::encode(*ss2), v.ss);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENVELOPE_KAT: &str = include_str!("pqseal/envelope-v1-kat.hex");

    const KAT_SEED: &str = "7f9c2ba4e88f827d616045507605853ed73b8093f6efbc88eb1a6eacfa66ef26";
    const KAT_ESEED: &str = "3cb1eea988004b93103cfb0aeefd2a686e01fa4a58e8a3639ca8a1e3f9ae57e235b8cc873c23dc62b8d260169afa2f75ab916a58d974918835d25e6a435085b2";

    fn kat_key() -> SecretKey {
        SecretKey::from_bytes(&hex::decode(KAT_SEED).unwrap()).unwrap()
    }

    #[test]
    fn envelope_known_answer() {
        let sk = kat_key();
        let eseed: [u8; 64] = hex::decode(KAT_ESEED).unwrap().try_into().unwrap();
        let (enc, ss) = kem::encapsulate_deterministic(sk.public_key().as_bytes(), &eseed);
        let env = seal_with(&enc, &ss, b"pqseal kat", b"keeper/kat").unwrap();
        assert_eq!(hex::encode(&env), ENVELOPE_KAT.trim());
        assert_eq!(open(&sk, &env, b"keeper/kat").unwrap(), b"pqseal kat");
    }

    #[test]
    fn round_trip_lengths() {
        let (sk, pk) = keygen();
        for len in [0usize, 1, 4095, 1 << 20] {
            let pt = vec![0xa5u8; len];
            let env = seal(&pk, &pt, b"ctx").unwrap();
            assert_eq!(env.len(), HEADER_LEN + ENC_LEN + len + TAG_LEN);
            assert_eq!(detect(&env), Some(VERSION));
            assert_eq!(open(&sk, &env, b"ctx").unwrap(), pt);
        }
    }

    #[test]
    fn fresh_kem_secret_per_seal() {
        let (_sk, pk) = keygen();
        let a = seal(&pk, b"same", b"").unwrap();
        let b = seal(&pk, b"same", b"").unwrap();
        assert_ne!(
            a[HEADER_LEN..HEADER_LEN + ENC_LEN],
            b[HEADER_LEN..HEADER_LEN + ENC_LEN]
        );
        assert_ne!(a[HEADER_LEN + ENC_LEN..], b[HEADER_LEN + ENC_LEN..]);
    }

    #[test]
    fn tamper_fails() {
        let (sk, pk) = keygen();
        let env = seal(&pk, b"secret", b"ctx").unwrap();
        for idx in [
            0,
            3,
            HEADER_LEN,
            HEADER_LEN + 1087,
            HEADER_LEN + ENC_LEN - 1,
            HEADER_LEN + ENC_LEN,
            env.len() - 1,
        ] {
            let mut bad = env.clone();
            bad[idx] ^= 0x01;
            assert_eq!(open(&sk, &bad, b"ctx"), Err(Error::Open), "byte {idx}");
        }
        assert_eq!(open(&sk, &env[..env.len() - 1], b"ctx"), Err(Error::Open));
        assert_eq!(
            open(&sk, &env[..HEADER_LEN + ENC_LEN], b"ctx"),
            Err(Error::Open)
        );
        assert_eq!(open(&sk, b"PQS", b"ctx"), Err(Error::Open));
        let mut v2 = env;
        v2[3] = 0x02;
        assert_eq!(open(&sk, &v2, b"ctx"), Err(Error::Open));
    }

    #[test]
    fn wrong_key_fails() {
        let (_sk, pk) = keygen();
        let (other, _) = keygen();
        let env = seal(&pk, b"secret", b"ctx").unwrap();
        assert_eq!(open(&other, &env, b"ctx"), Err(Error::Open));
    }

    #[test]
    fn wrong_aad_fails() {
        let (sk, pk) = keygen();
        let env = seal(&pk, b"secret", b"keeper/secret/v1:a").unwrap();
        assert_eq!(open(&sk, &env, b"keeper/secret/v1:b"), Err(Error::Open));
        assert_eq!(open(&sk, &env, b""), Err(Error::Open));
    }

    #[test]
    fn detect_routes_legacy_json() {
        assert_eq!(detect(br#"{"v":2}"#), None);
        assert_eq!(detect(b""), None);
        assert_eq!(detect(b"PQS\x01rest"), Some(1));
    }

    #[test]
    fn public_key_checks() {
        let (sk, pk) = keygen();
        assert_eq!(sk.public_key(), pk);
        assert!(PublicKey::from_bytes(pk.as_bytes()).is_ok());
        assert!(matches!(
            PublicKey::from_bytes(&pk.as_bytes()[1..]),
            Err(Error::Key)
        ));
        assert!(SecretKey::from_bytes(&[0u8; 31]).is_err());
    }
}
