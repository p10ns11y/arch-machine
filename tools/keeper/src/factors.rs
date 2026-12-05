//! Confirmation-gated share release.
//!
//! Confirmation proves *authorization to release a stored share*.
//! It must **never** be used alone to derive the vault root secret.

use crate::crypto::{unwrap_with_passphrase, CryptoError, PassphraseWrap, Share};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use hkdf::Hkdf;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use thiserror::Error;
use zeroize::Zeroize;

pub(crate) const DEVICE_HKDF_SALT: &[u8] = b"keeper-device-v1";
pub(crate) const DEVICE_HKDF_INFO: &[u8] = b"share-seal";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ShareRole {
    Passphrase,
    Offline,
    Device,
    YubiKey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Confirmation {
    /// Unlock passphrase-wrapped share.
    Passphrase(String),
    /// Load offline share from a file path (operator presents escrow).
    OfflineFile { path: std::path::PathBuf },
    /// Recompute local machine fingerprint and open device-sealed share.
    Device,
    /// Pre-computed YubiKey HMAC-SHA1 response for the enrolled challenge (share release only).
    YubiKey { response: Vec<u8> },
}

#[derive(Debug, Error)]
pub(crate) enum FactorError {
    #[error(transparent)]
    Crypto(#[from] CryptoError),
    #[error("confirmation cannot unlock any share: {0}")]
    Denied(String),
    #[error("YubiKey HMAC-SHA1 challenge-response is never the only factor")]
    YubiSoleFactor,
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Msg(String),
}

/// Refuse unlock when every confirmation is a YubiKey.
pub(crate) fn reject_sole_yubi_factor(confirmations: &[Confirmation]) -> Result<(), FactorError> {
    if !confirmations.is_empty()
        && confirmations
            .iter()
            .all(|c| matches!(c, Confirmation::YubiKey { .. }))
    {
        return Err(FactorError::YubiSoleFactor);
    }
    Ok(())
}

/// Stable-ish local machine fingerprint material (hashed). Not a root secret.
pub(crate) fn machine_fingerprint() -> Vec<u8> {
    let mut h = Sha256::new();
    h.update(b"keeper-machine-fp-v1");
    if let Ok(id) = fs::read_to_string("/etc/machine-id") {
        h.update(id.trim().as_bytes());
    }
    if let Ok(host) = fs::read_to_string("/etc/hostname") {
        h.update(host.trim().as_bytes());
    }
    // CPU model (best-effort)
    if let Ok(cpu) = fs::read_to_string("/proc/cpuinfo") {
        for line in cpu.lines() {
            if line.starts_with("model name") || line.starts_with("Hardware") {
                h.update(line.as_bytes());
                break;
            }
        }
    }
    h.finalize().to_vec()
}

#[cfg(test)]
/// Fingerprint from explicit components (for tests / pure confirmation≠key demos).
pub(crate) fn fingerprint_from_components(parts: &[&[u8]]) -> Vec<u8> {
    let mut h = Sha256::new();
    h.update(b"keeper-machine-fp-v1");
    for p in parts {
        h.update(p);
    }
    h.finalize().to_vec()
}

fn device_seal_key(fingerprint: &[u8]) -> Result<[u8; 32], FactorError> {
    let hk = Hkdf::<Sha256>::new(Some(DEVICE_HKDF_SALT), fingerprint);
    let mut okm = [0u8; 32];
    hk.expand(DEVICE_HKDF_INFO, &mut okm)
        .map_err(|_| FactorError::Msg("device hkdf failed".into()))?;
    Ok(okm)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SealedShareBlob {
    pub v: u32,
    pub role: ShareRole,
    pub share_id: u8,
    pub nonce: String,
    pub ct: String,
    /// For knowledge: scrypt salt (base64).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub salt: Option<String>,
}

fn aead_seal(key: &[u8; 32], plain: &[u8]) -> Result<(Vec<u8>, Vec<u8>), FactorError> {
    let mut nonce = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut nonce);
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| FactorError::Msg("aead key".into()))?;
    let n = Nonce::from_slice(&nonce);
    let ct = cipher
        .encrypt(n, plain)
        .map_err(|_| FactorError::Msg("aead encrypt".into()))?;
    Ok((nonce.to_vec(), ct))
}

fn aead_open(key: &[u8; 32], nonce: &[u8], ct: &[u8]) -> Result<Vec<u8>, FactorError> {
    if nonce.len() != 12 {
        return Err(FactorError::Msg("bad nonce".into()));
    }
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| FactorError::Msg("aead key".into()))?;
    let n = Nonce::from_slice(nonce);
    cipher
        .decrypt(n, ct)
        .map_err(|_| FactorError::Denied("failed to open sealed share".into()))
}

/// Seal a Shamir share to the local device fingerprint.
pub(crate) fn seal_share_for_device(share: &Share, fingerprint: &[u8]) -> Result<SealedShareBlob, FactorError> {
    let mut key = device_seal_key(fingerprint)?;
    let payload = bincode_share(share);
    let (nonce, ct) = aead_seal(&key, &payload)?;
    key.zeroize();
    Ok(SealedShareBlob {
        v: 1,
        role: ShareRole::Device,
        share_id: share.id,
        nonce: B64.encode(nonce),
        ct: B64.encode(ct),
        salt: None,
    })
}

pub(crate) fn open_share_for_device(
    blob: &SealedShareBlob,
    fingerprint: &[u8],
) -> Result<Share, FactorError> {
    if blob.role != ShareRole::Device {
        return Err(FactorError::Denied("not a device share".into()));
    }
    let mut key = device_seal_key(fingerprint)?;
    let nonce = B64.decode(&blob.nonce).map_err(|e| FactorError::Msg(e.to_string()))?;
    let ct = B64.decode(&blob.ct).map_err(|e| FactorError::Msg(e.to_string()))?;
    let plain = aead_open(&key, &nonce, &ct)?;
    key.zeroize();
    decode_share_payload(&plain, blob.share_id)
}

fn bincode_share(share: &Share) -> Vec<u8> {
    // id || data
    let mut v = Vec::with_capacity(1 + share.data.len());
    v.push(share.id);
    v.extend_from_slice(&share.data);
    v
}

fn decode_share_payload(plain: &[u8], expected_id: u8) -> Result<Share, FactorError> {
    if plain.is_empty() {
        return Err(FactorError::Msg("empty share payload".into()));
    }
    let id = plain[0];
    if id != expected_id {
        return Err(FactorError::Msg("share id mismatch".into()));
    }
    Ok(Share {
        id,
        data: plain[1..].to_vec(),
    })
}

/// Pure multi-confirm release: collect released shares; never derive root from confirmations alone.
pub(crate) fn release_shares_from_confirmations(
    confirmations: &[Confirmation],
    passphrase_wrap: Option<&PassphraseWrap>,
    device_blob: Option<&SealedShareBlob>,
    yubi_blob: Option<&crate::yubi::YubiShareBlob>,
    // Override fingerprint for tests; None = live machine fingerprint.
    fingerprint_override: Option<&[u8]>,
) -> Result<Vec<Share>, FactorError> {
    let mut out = Vec::new();
    let live_fp;
    let fp: &[u8] = if let Some(f) = fingerprint_override {
        f
    } else {
        live_fp = machine_fingerprint();
        &live_fp
    };

    for c in confirmations {
        match c {
            Confirmation::Passphrase(p) => {
                let wrap = passphrase_wrap
                    .ok_or_else(|| FactorError::Denied("no passphrase wrap enrolled".into()))?;
                let data = unwrap_with_passphrase(wrap, p)?;
                out.push(Share {
                    id: wrap.share_id,
                    data,
                });
            }
            Confirmation::OfflineFile { path } => {
                // Offline share is carried by the confirmation path itself (file contents).
                if !path.is_file() {
                    return Err(FactorError::Msg(format!(
                        "escrow file not found: {}",
                        path.display()
                    )));
                }
                let raw = fs::read_to_string(path)?;
                let sj: crate::crypto::ShareJson = serde_json::from_str(&raw)?;
                out.push(Share::try_from(sj)?);
            }
            Confirmation::Device => {
                let blob = device_blob
                    .ok_or_else(|| FactorError::Denied("no device share enrolled".into()))?;
                out.push(open_share_for_device(blob, fp)?);
            }
            Confirmation::YubiKey { response } => {
                let blob = yubi_blob
                    .ok_or_else(|| FactorError::Denied("no yubikey share enrolled".into()))?;
                out.push(crate::yubi::open_share_for_yubi(blob, response)?);
            }
        }
    }

    // Dedup by share id (last wins)
    let mut map = std::collections::BTreeMap::new();
    for s in out {
        map.insert(s.id, s);
    }
    Ok(map.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{generate_root, shamir_combine, shamir_split};

    #[test]
    fn device_and_offline_release_two_shares_not_root() {
        let secret = generate_root();
        let shares = shamir_split(&secret, 3, 4).unwrap();
        let fp = fingerprint_from_components(&[b"test-machine-a"]);
        let dev_blob = seal_share_for_device(&shares[2], &fp).unwrap();

        let fp_bad = fingerprint_from_components(&[b"other-machine"]);
        assert!(open_share_for_device(&dev_blob, &fp_bad).is_err());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("off.json");
        let offline_json = crate::crypto::ShareJson::from(&shares[1]);
        std::fs::write(&path, serde_json::to_string(&offline_json).unwrap()).unwrap();

        let released = release_shares_from_confirmations(
            &[Confirmation::Device, Confirmation::OfflineFile { path }],
            None,
            Some(&dev_blob),
            None,
            Some(&fp),
        )
        .unwrap();
        assert_eq!(released.len(), 2);
        assert!(shamir_combine(&released, 3).is_err());
    }

    #[test]
    fn device_and_offline_reconstruct_at_k2() {
        let secret = generate_root();
        let shares = shamir_split(&secret, 2, 3).unwrap();
        let fp = fingerprint_from_components(&[b"ci-machine"]);
        let dev_blob = seal_share_for_device(&shares[2], &fp).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("off.json");
        let offline_json = crate::crypto::ShareJson::from(&shares[1]);
        std::fs::write(&path, serde_json::to_string(&offline_json).unwrap()).unwrap();

        let released = release_shares_from_confirmations(
            &[Confirmation::OfflineFile { path }, Confirmation::Device],
            None,
            Some(&dev_blob),
            None,
            Some(&fp),
        )
        .unwrap();
        assert_eq!(released.len(), 2);
        assert_eq!(shamir_combine(&released, 2).unwrap(), secret);
    }

    #[test]
    fn reject_sole_yubi_factor_even_with_two_yubi_confirmations() {
        let solo = [Confirmation::YubiKey {
            response: vec![1, 2, 3],
        }];
        assert!(matches!(
            reject_sole_yubi_factor(&solo),
            Err(FactorError::YubiSoleFactor)
        ));
        let two_yubi = [
            Confirmation::YubiKey {
                response: vec![1],
            },
            Confirmation::YubiKey {
                response: vec![2],
            },
        ];
        assert!(matches!(
            reject_sole_yubi_factor(&two_yubi),
            Err(FactorError::YubiSoleFactor)
        ));
        let with_pass = [
            Confirmation::YubiKey {
                response: vec![1],
            },
            Confirmation::Passphrase("other-factor".into()),
        ];
        assert!(reject_sole_yubi_factor(&with_pass).is_ok());
        assert!(reject_sole_yubi_factor(&[]).is_ok());
    }
}
