//! Init / unlock / put / get / status / drill / recover.
//!
//! # Simple model (default, meta.version = 4)
//!
//! **Any 2 of 3:** passphrase · offline escrow · device fingerprint.
//!
//! | Path | What you need |
//! |------|----------------|
//! | Daily get/put | passphrase only (device auto) |
//! | Forgot passphrase | offline file + this machine |
//! | New machine (vault files + escrow) | passphrase + offline |
//!
//! Knowledge factor is **gone** from the default path (it was a second password).
//! Confirmation never KDFs the root alone. Public ISP IP is never a factor.

use crate::crypto::{
    generate_root, open_hybrid, open_under_root, shamir_combine, shamir_split,
    unwrap_with_passphrase, wrap_with_passphrase, Sealed, ShareJson, CANARY_PLAINTEXT,
    PQSEAL_ALGORITHM,
};
use crate::pqseal;
use crate::factors::{
    machine_fingerprint, reject_sole_yubi_factor, release_shares_from_confirmations,
    seal_share_for_device, Confirmation, FactorError,
};
// Yubi enroll uses seal_share_for_device + machine_fingerprint above.
use crate::store::{
    default_escrow_pending_path, ensure_root, escrow_pending_warning, read_canary_bytes,
    read_device_blob, read_meta, read_passphrase_wrap, read_pq_dk_wrap, read_secret_bytes,
    read_yubi_blob, same_escrow_path, sync_escrow_pending_stale_flag, write_bytes_atomic,
    write_device_blob, write_escrow_to_path, write_meta, write_passphrase_wrap,
    write_secret_envelope, write_yubi_blob, yubi_blob_exists, Meta, Paths, StoreError,
};
use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::Zeroizing;
use crate::yubi::{open_yubi_share_with_backend, seal_share_for_yubi, YubiChallenge, YubiError};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde::Serialize;
use std::path::Path;
use thiserror::Error;

/// Simple protocol: need any 2 of 3 enrolled factors.
pub(crate) const DEFAULT_K: u8 = 2;
pub(crate) const DEFAULT_N: u8 = 3;
/// Meta schema for simple vaults.
pub(crate) const META_VERSION: u32 = 4;

#[derive(Debug, Error)]
pub(crate) enum CeremonyError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Crypto(#[from] crate::crypto::CryptoError),
    #[error(transparent)]
    Factor(#[from] FactorError),
    #[error(transparent)]
    Yubi(#[from] YubiError),
    #[error("{0}")]
    Msg(String),
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EnrollYubiResult {
    pub ok: bool,
    pub k: u8,
    pub n: u8,
    pub slot: u8,
    pub factors: Vec<&'static str>,
    pub model: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InitResult {
    pub k: u8,
    pub n: u8,
    pub drill_proven: bool,
    pub seal_algorithm: String,
    pub factors: Vec<&'static str>,
    pub model: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Status {
    pub exists: bool,
    pub healthy: bool,
    pub drill_proven: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub k: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub n: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seal_algorithm: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub factors: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<&'static str>,
    pub reason: String,
    /// Operator-facing mental model (one card).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remember: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_offline: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free: Option<&'static str>,
    /// Loop default escrow path under vault root.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub escrow_default_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub escrow_default_exists: Option<bool>,
    /// Additive operator warnings (omitted when empty).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DrillResult {
    pub ok: bool,
    pub canary_ok: bool,
    pub drill_proven: bool,
    pub path: String,
}

fn now_secs() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs().to_string())
        .unwrap_or_else(|_| "0".into())
}

const XWING_SEED_INFO: &[u8] = b"keeper/x-wing-seed/v1";
const CANARY_AAD: &[u8] = b"keeper/canary/v1";

fn secret_aad(name: &str) -> Vec<u8> {
    [b"keeper/secret/v1:".as_slice(), name.as_bytes()].concat()
}

fn legacy_seed_from_root(root_path: &Path, r: &[u8]) -> Result<Zeroizing<Vec<u8>>, CeremonyError> {
    let wrap = read_pq_dk_wrap(root_path)?;
    Ok(Zeroizing::new(open_under_root(r, &wrap)?))
}

fn xwing_key(r: &[u8]) -> Result<pqseal::SecretKey, CeremonyError> {
    if r.len() != crate::crypto::ROOT_LEN {
        return Err(CeremonyError::Msg("root must be 32 bytes".into()));
    }
    let mut seed = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(None, r)
        .expand(XWING_SEED_INFO, &mut seed[..])
        .map_err(|_| CeremonyError::Msg("x-wing seed derivation failed".into()))?;
    pqseal::SecretKey::from_bytes(&seed[..])
        .map_err(|_| CeremonyError::Msg("x-wing seed: bad length".into()))
}

fn open_blob(
    root_path: &Path,
    r: &[u8],
    bytes: &[u8],
    aad: &[u8],
    envelope: bool,
) -> Result<Zeroizing<Vec<u8>>, CeremonyError> {
    if envelope != pqseal::detect(bytes).is_some() {
        return Err(CeremonyError::Msg(
            if envelope {
                "sealed file lacks the PQS envelope magic"
            } else {
                "legacy file holds a PQS envelope"
            }
            .into(),
        ));
    }
    if envelope {
        return pqseal::open(&xwing_key(r)?, bytes, aad)
            .map(Zeroizing::new)
            .map_err(|_| CeremonyError::Crypto(crate::crypto::CryptoError::Aead));
    }
    let sealed: Sealed = serde_json::from_slice(bytes).map_err(StoreError::from)?;
    let seed = legacy_seed_from_root(root_path, r)?;
    Ok(Zeroizing::new(open_hybrid(&seed, &sealed)?))
}

fn seal_blob(sk: &pqseal::SecretKey, plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>, CeremonyError> {
    let envelope = pqseal::seal(&sk.public_key(), plaintext, aad)
        .map_err(|_| CeremonyError::Msg("pqseal: seal failed".into()))?;
    let back = Zeroizing::new(
        pqseal::open(sk, &envelope, aad)
            .map_err(|_| CeremonyError::Msg("pqseal: read-back failed".into()))?,
    );
    if back.as_slice() != plaintext {
        return Err(CeremonyError::Msg("pqseal: read-back mismatch".into()));
    }
    Ok(envelope)
}

fn legacy_secret_names(root: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(root.join("secrets")) else {
        return vec![];
    };
    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().into_string().ok()?;
            n.strip_suffix(".sealed.json").map(|s| s.to_string())
        })
        .collect();
    names.sort();
    names
}

fn move_to_envelope(
    root: &Path,
    r: &[u8],
    sk: &pqseal::SecretKey,
    legacy_path: &Path,
    envelope_path: &Path,
    aad: &[u8],
) -> Result<(), CeremonyError> {
    let plain = if envelope_path.exists() {
        let bytes = std::fs::read(envelope_path).map_err(StoreError::from)?;
        open_blob(root, r, &bytes, aad, true)?
    } else {
        let legacy = std::fs::read(legacy_path).map_err(StoreError::from)?;
        let plain = open_blob(root, r, &legacy, aad, false)?;
        write_bytes_atomic(envelope_path, &seal_blob(sk, &plain, aad)?)?;
        let bytes = std::fs::read(envelope_path).map_err(StoreError::from)?;
        let back = open_blob(root, r, &bytes, aad, true)?;
        if back.as_slice() != plain.as_slice() {
            return Err(CeremonyError::Msg("reseal: verify mismatch".into()));
        }
        plain
    };
    drop(plain);
    std::fs::remove_file(legacy_path).map_err(StoreError::from)?;
    Ok(())
}

/// Legacy files are removed only once an envelope for the same name opens; failures stay in place.
fn reseal_legacy(root: &Path, r: &[u8], sk: &pqseal::SecretKey) -> usize {
    let paths = Paths::new(root);
    let mut remaining = 0usize;
    for name in legacy_secret_names(root) {
        let moved = move_to_envelope(
            root,
            r,
            sk,
            &paths.secret(&name),
            &paths.secret_envelope(&name),
            &secret_aad(&name),
        );
        if moved.is_err() {
            remaining += 1;
        }
    }
    if paths.canary().exists() {
        let moved = move_to_envelope(
            root,
            r,
            sk,
            &paths.canary(),
            &paths.canary_envelope(),
            CANARY_AAD,
        );
        if moved.is_err() {
            remaining += 1;
        }
    }
    remaining
}

fn migrate_on_write(root: &Path, r: &[u8]) -> Result<pqseal::SecretKey, CeremonyError> {
    let sk = xwing_key(r)?;
    if reseal_legacy(root, r, &sk) == 0 {
        if let Some(mut meta) = read_meta(root)? {
            if meta.seal_algorithm != PQSEAL_ALGORITHM {
                meta.seal_algorithm = PQSEAL_ALGORITHM.into();
                write_meta(root, &meta)?;
            }
        }
    }
    Ok(sk)
}

/// Init simple vault: k=2 n=3 (passphrase, offline, device). No knowledge factor.
pub(crate) fn init_vault(
    root: &Path,
    passphrase: &str,
    escrow_path: &Path,
) -> Result<InitResult, CeremonyError> {
    init_vault_with_fingerprint(root, passphrase, escrow_path, None)
}

/// Init with optional device fingerprint override (tests / rebind simulation).
pub(crate) fn init_vault_with_fingerprint(
    root: &Path,
    passphrase: &str,
    escrow_path: &Path,
    device_fingerprint: Option<&[u8]>,
) -> Result<InitResult, CeremonyError> {
    let k = DEFAULT_K;
    let n = DEFAULT_N;
    if passphrase.is_empty() {
        return Err(CeremonyError::Msg("init: passphrase required".into()));
    }
    if root.join("meta.json").exists() {
        return Err(CeremonyError::Msg("init: vault already exists at root".into()));
    }
    same_escrow_path(escrow_path, &default_escrow_pending_path(root))?;
    ensure_root(root)?;

    let r = generate_root();
    let shares = shamir_split(&r, k, n)?;
    let pass_share = &shares[0];
    let offline_share = &shares[1];
    let device_share = &shares[2];

    let wrap = wrap_with_passphrase(&pass_share.data, pass_share.id, passphrase)?;
    write_passphrase_wrap(root, &wrap)?;
    write_escrow_to_path(root, escrow_path, &ShareJson::from(offline_share))?;

    let live;
    let fp: &[u8] = if let Some(f) = device_fingerprint {
        f
    } else {
        live = machine_fingerprint();
        &live
    };
    let dev_blob = seal_share_for_device(device_share, fp)?;
    write_device_blob(root, &dev_blob)?;

    let sk = xwing_key(&r)?;
    let canary = seal_blob(&sk, CANARY_PLAINTEXT.as_bytes(), CANARY_AAD)?;
    write_bytes_atomic(&Paths::new(root).canary_envelope(), &canary)?;

    let mut meta = Meta {
        version: META_VERSION,
        k,
        n,
        drill_proven: false,
        created_at: now_secs(),
        kdf: "scrypt".into(),
        seal_algorithm: PQSEAL_ALGORITHM.into(),
        factors: vec![
            "passphrase".into(),
            "offline".into(),
            "device".into(),
        ],
        last_drill_at: None,
        escrow_pending_stale: None,
    };
    sync_escrow_pending_stale_flag(root, escrow_path, &mut meta)?;
    write_meta(root, &meta)?;

    Ok(InitResult {
        k,
        n,
        drill_proven: false,
        seal_algorithm: PQSEAL_ALGORITHM.into(),
        factors: vec!["passphrase", "offline", "device"],
        model: "any-2-of-3",
    })
}

/// Floor k so disk cannot weaken policy below protocol default for this vault shape.
pub(crate) fn effective_threshold(meta_k: u8, meta_n: u8) -> Result<u8, CeremonyError> {
    if meta_n < DEFAULT_N {
        return Err(CeremonyError::Msg(format!(
            "policy n={meta_n} below protocol DEFAULT_N={DEFAULT_N}"
        )));
    }
    let k = meta_k.max(DEFAULT_K);
    if k > meta_n {
        return Err(CeremonyError::Msg(format!(
            "invalid policy k={k} > n={meta_n}"
        )));
    }
    Ok(k)
}

fn reconstruct_root(
    root: &Path,
    confirmations: &[Confirmation],
    fingerprint_override: Option<&[u8]>,
) -> Result<Vec<u8>, CeremonyError> {
    reject_sole_yubi_factor(confirmations)?;
    let meta = read_meta(root)?.ok_or_else(|| CeremonyError::Msg("no vault".into()))?;
    let k = effective_threshold(meta.k, meta.n)?;
    let wrap = read_passphrase_wrap(root).ok();
    let device_blob = read_device_blob(root).ok();
    let yubi_blob = read_yubi_blob(root).ok();

    let released = release_shares_from_confirmations(
        confirmations,
        wrap.as_ref(),
        device_blob.as_ref(),
        yubi_blob.as_ref(),
        fingerprint_override,
    )?;

    if released.len() < k as usize {
        return Err(CeremonyError::Msg(format!(
            "insufficient shares: got {} need {} (any 2 of enrolled factors; yubikey alone never enough)",
            released.len(),
            k
        )));
    }
    Ok(shamir_combine(&released, k)?)
}

fn yubi_response_for_root(
    root: &Path,
    backend: &dyn YubiChallenge,
) -> Result<Vec<u8>, CeremonyError> {
    let blob = read_yubi_blob(root)?;
    let challenge = B64
        .decode(&blob.challenge_b64)
        .map_err(|e| CeremonyError::Msg(format!("yubi challenge: {e}")))?;
    Ok(backend.challenge_response(&challenge)?)
}

/// Strong path: YubiKey + device (no passphrase).
pub(crate) fn unlock_yubi_device(
    root: &Path,
    backend: &dyn YubiChallenge,
) -> Result<Vec<u8>, CeremonyError> {
    refuse_yubi_mock_with_secrets(root)?;
    let response = yubi_response_for_root(root, backend)?;
    reconstruct_root(
        root,
        &[
            Confirmation::YubiKey { response },
            Confirmation::Device,
        ],
        None,
    )
}

/// Strong path: YubiKey + offline escrow.
pub(crate) fn unlock_yubi_escrow(
    root: &Path,
    escrow_path: &Path,
    backend: &dyn YubiChallenge,
) -> Result<Vec<u8>, CeremonyError> {
    refuse_yubi_mock_with_secrets(root)?;
    let response = yubi_response_for_root(root, backend)?;
    reconstruct_root(
        root,
        &[
            Confirmation::YubiKey { response },
            Confirmation::OfflineFile {
                path: escrow_path.to_path_buf(),
            },
        ],
        None,
    )
}

/// Enroll YubiKey as 4th share; re-split k=2 n=4. Requires passphrase + rewrite of offline escrow.
pub(crate) fn enroll_yubikey(
    root: &Path,
    passphrase: &str,
    escrow_path: &Path,
    backend: &dyn YubiChallenge,
) -> Result<EnrollYubiResult, CeremonyError> {
    if yubi_blob_exists(root) {
        return Err(CeremonyError::Msg(
            "yubikey already enrolled (re-enroll not supported in this release)".into(),
        ));
    }
    refuse_yubi_mock_with_secrets(root)?;
    let r = unlock_daily(root, passphrase)?;
    let k = DEFAULT_K;
    let n = 4u8;
    let shares = shamir_split(&r, k, n)?;
    let pass_share = &shares[0];
    let offline_share = &shares[1];
    let device_share = &shares[2];
    let yubi_share = &shares[3];

    let wrap = wrap_with_passphrase(&pass_share.data, pass_share.id, passphrase)?;
    same_escrow_path(escrow_path, &default_escrow_pending_path(root))?;
    write_passphrase_wrap(root, &wrap)?;
    write_escrow_to_path(root, escrow_path, &ShareJson::from(offline_share))?;

    let fp = machine_fingerprint();
    let dev_blob = seal_share_for_device(device_share, &fp)?;
    write_device_blob(root, &dev_blob)?;

    let yubi_blob = seal_share_for_yubi(yubi_share, backend)?;
    write_yubi_blob(root, &yubi_blob)?;

    // Prove solo Yubi cannot open (defensive: open share only, not root)
    let _opened = open_yubi_share_with_backend(&yubi_blob, backend)?;

    let mut meta = read_meta(root)?.ok_or_else(|| CeremonyError::Msg("no vault".into()))?;
    meta.k = k;
    meta.n = n;
    meta.factors = vec![
        "passphrase".into(),
        "offline".into(),
        "device".into(),
        "yubikey".into(),
    ];
    // Re-split invalidates offline escrow and factor bindings — require a fresh drill.
    meta.drill_proven = false;
    meta.last_drill_at = None;
    sync_escrow_pending_stale_flag(root, escrow_path, &mut meta)?;
    write_meta(root, &meta)?;

    Ok(EnrollYubiResult {
        ok: true,
        k,
        n,
        slot: backend.slot(),
        factors: vec!["passphrase", "offline", "device", "yubikey"],
        model: model_label(true),
    })
}

/// Status/enroll model string from whether YubiKey share is enrolled.
pub(crate) fn model_label(yubi_enrolled: bool) -> &'static str {
    if yubi_enrolled {
        "any-2-of-4-strong-yubi"
    } else {
        "any-2-of-3"
    }
}

/// True if vault already has at least one named sealed secret (not just canary).
pub(crate) fn vault_has_named_secrets(root: &Path) -> bool {
    let dir = root.join("secrets");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return false;
    };
    rd.flatten().any(|e| {
        e.path()
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.ends_with(".sealed.json") || n.ends_with(".pqs"))
            .unwrap_or(false)
    })
}

/// Refuse mock YubiKey backend when the vault already holds real secrets.
/// Override for intentional CI: `KEEPER_ALLOW_YUBI_MOCK=1`.
pub(crate) fn refuse_yubi_mock_with_secrets(root: &Path) -> Result<(), CeremonyError> {
    let mock_on = std::env::var("KEEPER_YUBI_MOCK_SECRET")
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    let allow = std::env::var("KEEPER_ALLOW_YUBI_MOCK")
        .map(|s| s == "1" || s.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    if mock_on && vault_has_named_secrets(root) && !allow {
        return Err(CeremonyError::Msg(
            "KEEPER_YUBI_MOCK_SECRET is set but vault already has named secrets — \
             refuse mock hardware path (unset mock, use practice vault, or set KEEPER_ALLOW_YUBI_MOCK=1 for CI only)"
                .into(),
        ));
    }
    Ok(())
}

/// Daily unlock: passphrase + this machine (k=2).
pub(crate) fn unlock_daily(root: &Path, passphrase: &str) -> Result<Vec<u8>, CeremonyError> {
    unlock_daily_with_fingerprint(root, passphrase, None)
}

/// Daily unlock with optional device fingerprint override (tests / rebind).
pub(crate) fn unlock_daily_with_fingerprint(
    root: &Path,
    passphrase: &str,
    fingerprint: Option<&[u8]>,
) -> Result<Vec<u8>, CeremonyError> {
    reconstruct_root(
        root,
        &[
            Confirmation::Passphrase(passphrase.into()),
            Confirmation::Device,
        ],
        fingerprint,
    )
}

/// Forgot-passphrase / recover unlock: offline escrow + this machine.
pub(crate) fn unlock_with_escrow(root: &Path, escrow_path: &Path) -> Result<Vec<u8>, CeremonyError> {
    reconstruct_root(
        root,
        &[
            Confirmation::OfflineFile {
                path: escrow_path.to_path_buf(),
            },
            Confirmation::Device,
        ],
        None,
    )
}

/// New machine (or no device blob): passphrase + offline escrow.
pub(crate) fn unlock_passphrase_and_escrow(
    root: &Path,
    passphrase: &str,
    escrow_path: &Path,
) -> Result<Vec<u8>, CeremonyError> {
    reconstruct_root(
        root,
        &[
            Confirmation::Passphrase(passphrase.into()),
            Confirmation::OfflineFile {
                path: escrow_path.to_path_buf(),
            },
        ],
        None,
    )
}

fn open_named(root: &Path, r: &[u8], name: &str) -> Result<String, CeremonyError> {
    let (bytes, envelope) = read_secret_bytes(root, name)?;
    let plain = open_blob(root, r, &bytes, &secret_aad(name), envelope)?;
    String::from_utf8(plain.to_vec()).map_err(|_| CeremonyError::Msg("secret is not utf-8".into()))
}

fn seal_named(root: &Path, r: &[u8], name: &str, value: &str) -> Result<(), CeremonyError> {
    crate::store::sanitize_name(name)?;
    let sk = migrate_on_write(root, r)?;
    let envelope = seal_blob(&sk, value.as_bytes(), &secret_aad(name))?;
    write_secret_envelope(root, name, &envelope)?;
    let legacy = Paths::new(root).secret(name);
    if legacy.exists() {
        std::fs::remove_file(legacy).map_err(StoreError::from)?;
    }
    Ok(())
}

pub(crate) fn put_secret(root: &Path, passphrase: &str, name: &str, value: &str) -> Result<(), CeremonyError> {
    let r = unlock_daily(root, passphrase)?;
    seal_named(root, &r, name, value)
}

/// Get via daily path (passphrase + device).
pub(crate) fn get_secret(root: &Path, passphrase: &str, name: &str) -> Result<String, CeremonyError> {
    let r = unlock_daily(root, passphrase)?;
    open_named(root, &r, name)
}

/// List named sealed secrets (no unlock).
pub(crate) fn list_secret_names(root: &Path) -> Vec<String> {
    let dir = root.join("secrets");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return vec![];
    };
    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().into_string().ok()?;
            n.strip_suffix(".sealed.json")
                .or_else(|| n.strip_suffix(".pqs"))
                .filter(|s| !s.starts_with('.'))
                .map(|s| s.to_string())
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PassphraseChangeResult {
    pub ok: bool,
    pub path: &'static str,
    pub escrow_rewritten: bool,
    pub secrets_intact: bool,
    pub hint: &'static str,
}

/// Change passphrase **without re-splitting root** (secrets stay under same PQ seals).
/// Needs current passphrase + this device (daily path). Escrow unchanged.
pub(crate) fn change_passphrase(
    root: &Path,
    old_passphrase: &str,
    new_passphrase: &str,
) -> Result<PassphraseChangeResult, CeremonyError> {
    if new_passphrase.is_empty() {
        return Err(CeremonyError::Msg("new passphrase required".into()));
    }
    if new_passphrase == old_passphrase {
        return Err(CeremonyError::Msg("new passphrase must differ from old".into()));
    }
    // Prove we can open with old path, then re-wrap only the passphrase share.
    let _r = unlock_daily(root, old_passphrase)?;
    let wrap = read_passphrase_wrap(root)?;
    let share_data = unwrap_with_passphrase(&wrap, old_passphrase)
        .map_err(|e| CeremonyError::Crypto(e))?;
    let new_wrap = wrap_with_passphrase(&share_data, wrap.share_id, new_passphrase)?;
    write_passphrase_wrap(root, &new_wrap)?;
    // Verify new path opens
    let _ = unlock_daily(root, new_passphrase)?;
    Ok(PassphraseChangeResult {
        ok: true,
        path: "rewrap-passphrase-share",
        escrow_rewritten: false,
        secrets_intact: true,
        hint: "escrow + device shares unchanged; use NEW passphrase for daily get/put",
    })
}

/// Set a **new** passphrase when the old one is forgotten (same machine).
/// Reconstructs root with offline escrow + device, re-splits shares, rewrites escrow.
/// Named secrets remain open under the same root after re-split.
pub(crate) fn reset_passphrase_with_escrow(
    root: &Path,
    escrow_path: &Path,
    new_passphrase: &str,
) -> Result<PassphraseChangeResult, CeremonyError> {
    if new_passphrase.is_empty() {
        return Err(CeremonyError::Msg("new passphrase required".into()));
    }
    let meta = read_meta(root)?.ok_or_else(|| CeremonyError::Msg("no vault".into()))?;
    let r = unlock_with_escrow(root, escrow_path)?;
    let k = effective_threshold(meta.k, meta.n)?;
    let n = meta.n.max(DEFAULT_N);
    // Only n=3 simple path without yubi here; yubi-enrolled vaults need enroll path after.
    if yubi_blob_exists(root) {
        return Err(CeremonyError::Msg(
            "reset-passphrase: YubiKey enrolled — use rebind + enroll-yubikey instead (this release)"
                .into(),
        ));
    }
    let shares = shamir_split(&r, k, n)?;
    let pass_share = &shares[0];
    let offline_share = &shares[1];
    let device_share = &shares[2];
    let wrap = wrap_with_passphrase(&pass_share.data, pass_share.id, new_passphrase)?;
    same_escrow_path(escrow_path, &default_escrow_pending_path(root))?;
    write_passphrase_wrap(root, &wrap)?;
    write_escrow_to_path(root, escrow_path, &ShareJson::from(offline_share))?;
    let fp = machine_fingerprint();
    let dev_blob = seal_share_for_device(device_share, &fp)?;
    write_device_blob(root, &dev_blob)?;
    let mut meta = meta;
    meta.drill_proven = false;
    meta.last_drill_at = None;
    sync_escrow_pending_stale_flag(root, escrow_path, &mut meta)?;
    write_meta(root, &meta)?;
    let _ = unlock_daily(root, new_passphrase)?;
    Ok(PassphraseChangeResult {
        ok: true,
        path: "escrow+device→resplit→new-passphrase",
        escrow_rewritten: true,
        secrets_intact: true,
        hint: "copy NEW escrow offline; run recover once; daily get uses NEW passphrase",
    })
}

/// Get without passphrase: offline escrow + device (same as recover path).
pub(crate) fn get_secret_with_escrow(
    root: &Path,
    escrow_path: &Path,
    name: &str,
) -> Result<String, CeremonyError> {
    let r = unlock_with_escrow(root, escrow_path)?;
    open_named(root, &r, name)
}

/// Put without passphrase: offline escrow + device (same as recover path).
pub(crate) fn put_secret_with_escrow(
    root: &Path,
    escrow_path: &Path,
    name: &str,
    value: &str,
) -> Result<(), CeremonyError> {
    let r = unlock_with_escrow(root, escrow_path)?;
    seal_named(root, &r, name, value)
}

/// Get via strong path: YubiKey + device.
pub(crate) fn get_secret_yubi_device(
    root: &Path,
    name: &str,
    backend: &dyn YubiChallenge,
) -> Result<String, CeremonyError> {
    let r = unlock_yubi_device(root, backend)?;
    open_named(root, &r, name)
}

/// Get via strong path: YubiKey + escrow.
pub(crate) fn get_secret_yubi_escrow(
    root: &Path,
    escrow_path: &Path,
    name: &str,
    backend: &dyn YubiChallenge,
) -> Result<String, CeremonyError> {
    let r = unlock_yubi_escrow(root, escrow_path, backend)?;
    open_named(root, &r, name)
}

/// Attempt unlock with **only** YubiKey (must fail for k=2).
pub(crate) fn try_unlock_yubi_only(
    root: &Path,
    backend: &dyn YubiChallenge,
) -> Result<Vec<u8>, CeremonyError> {
    let response = yubi_response_for_root(root, backend)?;
    reconstruct_root(root, &[Confirmation::YubiKey { response }], None)
}

fn status_warnings(root: &Path, stale: bool) -> Vec<String> {
    escrow_pending_warning(root, stale).into_iter().collect()
}

pub(crate) fn status(root: &Path) -> Result<Status, CeremonyError> {
    match read_meta(root)? {
        None => {
            let pending = default_escrow_pending_path(root);
            Ok(Status {
                exists: false,
                healthy: false,
                drill_proven: false,
                k: None,
                n: None,
                created_at: None,
                seal_algorithm: None,
                factors: None,
                model: None,
                reason: "no vault".into(),
                remember: None,
                store_offline: None,
                free: None,
                escrow_default_path: Some(pending.display().to_string()),
                escrow_default_exists: Some(pending.is_file()),
                warnings: status_warnings(root, false),
            })
        }
        Some(meta) => {
            let pending = default_escrow_pending_path(root);
            let yubi = yubi_blob_exists(root)
                || meta.factors.iter().any(|f| f == "yubikey");
            let healthy = meta.drill_proven;
            Ok(Status {
                exists: true,
                healthy,
                drill_proven: meta.drill_proven,
                k: Some(meta.k),
                n: Some(meta.n),
                created_at: Some(meta.created_at),
                seal_algorithm: Some(meta.seal_algorithm),
                factors: Some(meta.factors),
                model: Some(model_label(yubi)),
                reason: if healthy {
                    "drill-proven".into()
                } else if yubi {
                    "drill required once after re-split (enroll-yubikey rewrote escrow): recover --escrow <NEW file>"
                        .into()
                } else {
                    "drill required once: recover --escrow <file> (offline + this machine; no passphrase)"
                        .into()
                },
                remember: Some("ONE passphrase (head or password manager)"),
                store_offline: Some("ONE escrow file OFF this laptop (USB / other house)"),
                free: Some(if yubi {
                    "device + optional YubiKey (strong hardware share; never 1FA)"
                } else {
                    "device fingerprint (automatic); optional: enroll-yubikey for strong path"
                }),
                escrow_default_path: Some(pending.display().to_string()),
                escrow_default_exists: Some(pending.is_file()),
                warnings: status_warnings(root, meta.escrow_pending_stale == Some(true)),
            })
        }
    }
}

/// No-passphrase recovery + mark drill proven: offline + device.
pub(crate) fn recover_without_passphrase(
    root: &Path,
    escrow_path: &Path,
) -> Result<DrillResult, CeremonyError> {
    let mut meta = read_meta(root)?.ok_or_else(|| CeremonyError::Msg("drill: no vault".into()))?;
    let r = unlock_with_escrow(root, escrow_path)?;
    let (canary, envelope) = read_canary_bytes(root)?;
    let plain = open_blob(root, &r, &canary, CANARY_AAD, envelope)?;
    if plain.as_slice() != CANARY_PLAINTEXT.as_bytes() {
        return Err(CeremonyError::Msg("drill: canary mismatch".into()));
    }
    meta.drill_proven = true;
    meta.last_drill_at = Some(now_secs());
    write_meta(root, &meta)?;
    Ok(DrillResult {
        ok: true,
        canary_ok: true,
        drill_proven: true,
        path: "offline+device".into(),
    })
}

pub(crate) fn drill(root: &Path, escrow_path: &Path) -> Result<DrillResult, CeremonyError> {
    recover_without_passphrase(root, escrow_path)
}

#[cfg(test)]
pub(crate) fn recover_with_confirmations(
    root: &Path,
    confirmations: &[Confirmation],
    fingerprint_override: Option<&[u8]>,
) -> Result<Vec<u8>, CeremonyError> {
    reconstruct_root(root, confirmations, fingerprint_override)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RebindResult {
    pub ok: bool,
    pub k: u8,
    pub n: u8,
    pub model: &'static str,
    pub drill_proven: bool,
    pub path: &'static str,
    pub hint: &'static str,
}

/// Re-bind device share after reimage / new machine.
///
/// Reconstructs root with **passphrase + offline escrow** (no old device needed),
/// re-splits shares, seals the device share to the new fingerprint, rewrites escrow.
/// Clears drill_proven — operator must recover once on the new binding.
///
/// If YubiKey is enrolled, `yubi` backend is required to reseal the hardware share.
pub(crate) fn rebind_device(
    root: &Path,
    passphrase: &str,
    escrow_path: &Path,
    new_fingerprint: Option<&[u8]>,
    yubi: Option<&dyn YubiChallenge>,
) -> Result<RebindResult, CeremonyError> {
    if passphrase.is_empty() {
        return Err(CeremonyError::Msg("rebind: passphrase required".into()));
    }
    let meta = read_meta(root)?.ok_or_else(|| CeremonyError::Msg("rebind: no vault".into()))?;
    let yubi_enrolled = yubi_blob_exists(root) || meta.factors.iter().any(|f| f == "yubikey");
    if yubi_enrolled && yubi.is_none() {
        return Err(CeremonyError::Msg(
            "rebind: YubiKey enrolled — pass yubi backend (enroll path uses ykchalresp)"
                .into(),
        ));
    }

    // New machine path: P + O (old device fingerprint is gone)
    let r = unlock_passphrase_and_escrow(root, passphrase, escrow_path)?;

    let k = effective_threshold(meta.k, meta.n)?;
    let n = if yubi_enrolled { 4u8 } else { meta.n.max(DEFAULT_N) };
    let shares = shamir_split(&r, k, n)?;
    let pass_share = &shares[0];
    let offline_share = &shares[1];
    let device_share = &shares[2];

    let wrap = wrap_with_passphrase(&pass_share.data, pass_share.id, passphrase)?;
    same_escrow_path(escrow_path, &default_escrow_pending_path(root))?;
    write_passphrase_wrap(root, &wrap)?;
    write_escrow_to_path(root, escrow_path, &ShareJson::from(offline_share))?;

    let live;
    let fp: &[u8] = if let Some(f) = new_fingerprint {
        f
    } else {
        live = machine_fingerprint();
        &live
    };
    let dev_blob = seal_share_for_device(device_share, fp)?;
    write_device_blob(root, &dev_blob)?;

    if yubi_enrolled {
        let backend = yubi.expect("checked above");
        let yubi_share = &shares[3];
        let yubi_blob = seal_share_for_yubi(yubi_share, backend)?;
        write_yubi_blob(root, &yubi_blob)?;
    }

    let mut meta = meta;
    meta.k = k;
    meta.n = n;
    meta.drill_proven = false;
    meta.last_drill_at = None;
    if yubi_enrolled {
        meta.factors = vec![
            "passphrase".into(),
            "offline".into(),
            "device".into(),
            "yubikey".into(),
        ];
    } else {
        meta.factors = vec![
            "passphrase".into(),
            "offline".into(),
            "device".into(),
        ];
    }
    sync_escrow_pending_stale_flag(root, escrow_path, &mut meta)?;
    write_meta(root, &meta)?;

    Ok(RebindResult {
        ok: true,
        k,
        n,
        model: model_label(yubi_enrolled),
        drill_proven: false,
        path: "passphrase+offline→reseal-device",
        hint: "copy NEW escrow offline; then recover --escrow once; old device binding no longer opens",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::factors::Confirmation;
    use tempfile::tempdir;

    #[test]
    fn simple_daily_and_escrow_recover() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("vault");
        let escrow = dir.path().join("off.json");
        let pass = "unit-passphrase-long";

        let init = init_vault(&root, pass, &escrow).unwrap();
        assert_eq!(init.k, 2);
        assert_eq!(init.n, 3);
        assert_eq!(init.model, "any-2-of-3");
        assert!(init.seal_algorithm.contains("ML-KEM-768"));

        let st0 = status(&root).unwrap();
        assert!(!st0.healthy);
        assert!(st0.remember.is_some());

        put_secret(&root, pass, "demo", "hello-mfa").unwrap();
        assert_eq!(get_secret(&root, pass, "demo").unwrap(), "hello-mfa");
        assert!(put_secret(&root, "wrong", "x", "y").is_err());

        // No passphrase: escrow + device
        assert_eq!(
            get_secret_with_escrow(&root, &escrow, "demo").unwrap(),
            "hello-mfa"
        );

        let dr = drill(&root, &escrow).unwrap();
        assert!(dr.canary_ok);
        assert_eq!(dr.path, "offline+device");
        assert!(status(&root).unwrap().healthy);
    }

    #[test]
    fn passphrase_plus_offline_without_device_confirm() {
        // New machine path: P + O (device confirmation omitted)
        let dir = tempdir().unwrap();
        let root = dir.path().join("vault");
        let escrow = dir.path().join("off.json");
        init_vault(&root, "pass-new-machine-xx", &escrow).unwrap();
        put_secret(&root, "pass-new-machine-xx", "s", "val").unwrap();

        let r = unlock_passphrase_and_escrow(&root, "pass-new-machine-xx", &escrow).unwrap();
        assert_eq!(r.len(), 32);
    }

    #[test]
    fn single_factor_fails() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("vault");
        let escrow = dir.path().join("off.json");
        init_vault(&root, "pass-aaaa", &escrow).unwrap();

        let err = recover_with_confirmations(
            &root,
            &[Confirmation::Device],
            None,
        );
        assert!(err.is_err());

        let err2 = recover_with_confirmations(
            &root,
            &[Confirmation::Passphrase("pass-aaaa".into())],
            None,
        );
        assert!(err2.is_err());
    }

    #[test]
    fn meta_k_one_cannot_unlock_with_device_only() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("vault");
        let escrow = dir.path().join("off.json");
        init_vault(&root, "pass-eeee-long", &escrow).unwrap();

        let meta_path = root.join("meta.json");
        let mut meta: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
        meta["k"] = serde_json::json!(1);
        std::fs::write(&meta_path, serde_json::to_string_pretty(&meta).unwrap()).unwrap();

        assert_eq!(effective_threshold(1, 3).unwrap(), DEFAULT_K);

        let err = recover_with_confirmations(&root, &[Confirmation::Device], None);
        assert!(err.is_err(), "device alone must fail; err={err:?}");
        assert!(drill(&root, &escrow).is_ok());
    }

    #[test]
    fn effective_threshold_floors() {
        assert_eq!(effective_threshold(1, 3).unwrap(), 2);
        assert_eq!(effective_threshold(2, 3).unwrap(), 2);
        assert_eq!(effective_threshold(3, 4).unwrap(), 3);
        assert!(effective_threshold(2, 2).is_err());
    }

    #[test]
    fn yubi_plus_device_opens_yubi_alone_fails() {
        use crate::yubi::MockYubi;
        let dir = tempdir().unwrap();
        let root = dir.path().join("vault");
        let escrow = dir.path().join("off.json");
        let pass = "yubi-enroll-pass-xx";
        init_vault(&root, pass, &escrow).unwrap();
        // Enroll before named secrets so mock path is allowed under refuse_yubi_mock_with_secrets
        let y = MockYubi::from_seed("hardware-mock-seed");
        let er = enroll_yubikey(&root, pass, &escrow, &y).unwrap();
        assert_eq!(er.n, 4);
        assert!(er.factors.contains(&"yubikey"));
        put_secret(&root, pass, "tok", "secret-value-42").unwrap();

        // Solo YubiKey fails
        assert!(try_unlock_yubi_only(&root, &y).is_err());

        // Strong path: Y + device (library path with MockYubi — not env mock)
        assert_eq!(
            get_secret_yubi_device(&root, "tok", &y).unwrap(),
            "secret-value-42"
        );
        assert_eq!(
            get_secret_yubi_escrow(&root, &escrow, "tok", &y).unwrap(),
            "secret-value-42"
        );
        assert_eq!(get_secret(&root, pass, "tok").unwrap(), "secret-value-42");
    }

    #[test]
    fn yubi_alone_refused_even_if_meta_k_is_one() {
        use crate::yubi::MockYubi;
        let dir = tempdir().unwrap();
        let root = dir.path().join("vault");
        let escrow = dir.path().join("off.json");
        let pass = "yubi-sole-k1-pass-xx";
        init_vault(&root, pass, &escrow).unwrap();
        let y = MockYubi::from_seed("sole-factor-k1-seed");
        enroll_yubikey(&root, pass, &escrow, &y).unwrap();

        let meta_path = root.join("meta.json");
        let mut meta: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
        meta["k"] = serde_json::json!(1);
        std::fs::write(&meta_path, serde_json::to_string_pretty(&meta).unwrap()).unwrap();

        let err = try_unlock_yubi_only(&root, &y);
        assert!(
            matches!(
                err,
                Err(CeremonyError::Factor(FactorError::YubiSoleFactor))
            ),
            "solo YubiKey must be refused even if meta.k is 1; err={err:?}"
        );
    }

    #[test]
    fn enroll_yubikey_clears_drill_proven_and_status_model() {
        use crate::yubi::MockYubi;
        let dir = tempdir().unwrap();
        let root = dir.path().join("vault");
        let escrow = dir.path().join("off.json");
        let pass = "drill-reset-pass-xx";
        init_vault(&root, pass, &escrow).unwrap();
        drill(&root, &escrow).unwrap();
        assert!(status(&root).unwrap().healthy);
        assert_eq!(status(&root).unwrap().model, Some("any-2-of-3"));

        let y = MockYubi::from_seed("reset-drill-seed");
        enroll_yubikey(&root, pass, &escrow, &y).unwrap();

        let st = status(&root).unwrap();
        assert!(
            !st.healthy && !st.drill_proven,
            "enroll must clear drill; got healthy={} drill={}",
            st.healthy,
            st.drill_proven
        );
        assert_eq!(st.model, Some("any-2-of-4-strong-yubi"));
        assert_eq!(st.n, Some(4));
    }

    #[test]
    fn enroll_yubikey_marks_leftover_pending_stale() {
        use crate::store::{default_escrow_pending_path, read_meta};
        use crate::yubi::MockYubi;
        let dir = tempdir().unwrap();
        let root = dir.path().join("vault");
        let escrow = dir.path().join("off.json");
        let pending = default_escrow_pending_path(&root);
        let pass = "enroll-stale-pass-xx";
        init_vault(&root, pass, &escrow).unwrap();
        std::fs::copy(&escrow, &pending).unwrap();
        let leftover = std::fs::read(&pending).unwrap();

        let y = MockYubi::from_seed("enroll-stale-seed");
        enroll_yubikey(&root, pass, &escrow, &y).unwrap();

        assert_eq!(
            std::fs::read(&pending).unwrap(),
            leftover,
            "enroll must not rewrite a leftover PENDING file"
        );
        let meta = read_meta(&root).unwrap().expect("meta");
        assert_eq!(meta.escrow_pending_stale, Some(true));
    }

    #[test]
    fn mock_yubi_env_refused_when_named_secrets_exist() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("vault");
        let escrow = dir.path().join("off.json");
        let pass = "mock-refuse-pass-xx";
        init_vault(&root, pass, &escrow).unwrap();
        put_secret(&root, pass, "real", "payload").unwrap();
        std::env::set_var("KEEPER_YUBI_MOCK_SECRET", "should-refuse");
        let err = refuse_yubi_mock_with_secrets(&root);
        std::env::remove_var("KEEPER_YUBI_MOCK_SECRET");
        assert!(err.is_err(), "expected refuse when mock+secrets");
    }

    #[test]
    fn change_passphrase_keeps_secrets_and_escrow() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("vault");
        let escrow = dir.path().join("off.json");
        let old = "old-passphrase-xx";
        let new = "new-passphrase-yy";
        init_vault(&root, old, &escrow).unwrap();
        put_secret(&root, old, "demo", "secret-payload").unwrap();
        let escrow_before = std::fs::read_to_string(&escrow).unwrap();

        let res = change_passphrase(&root, old, new).unwrap();
        assert!(res.ok);
        assert!(!res.escrow_rewritten);
        assert!(res.secrets_intact);

        assert_eq!(get_secret(&root, new, "demo").unwrap(), "secret-payload");
        assert!(get_secret(&root, old, "demo").is_err());
        // Escrow file unchanged
        assert_eq!(std::fs::read_to_string(&escrow).unwrap(), escrow_before);
        // Escrow path still opens without new passphrase
        assert_eq!(
            get_secret_with_escrow(&root, &escrow, "demo").unwrap(),
            "secret-payload"
        );
    }

    #[test]
    fn reset_passphrase_with_escrow_forgets_old() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("vault");
        let escrow = dir.path().join("off.json");
        let old = "forgot-this-pass-xx";
        let new = "brand-new-pass-yy";
        init_vault(&root, old, &escrow).unwrap();
        put_secret(&root, old, "demo", "still-here").unwrap();

        let res = reset_passphrase_with_escrow(&root, &escrow, new).unwrap();
        assert!(res.ok);
        assert!(res.escrow_rewritten);
        assert_eq!(get_secret(&root, new, "demo").unwrap(), "still-here");
        assert!(get_secret(&root, old, "demo").is_err());
        assert_eq!(
            get_secret_with_escrow(&root, &escrow, "demo").unwrap(),
            "still-here"
        );
        assert!(!status(&root).unwrap().healthy); // drill cleared
    }

    #[test]
    fn put_secret_with_escrow_roundtrip() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("vault");
        let escrow = dir.path().join("off.json");
        let wrong = dir.path().join("wrong.json");
        let pass = "escrow-put-pass-xx";
        init_vault(&root, pass, &escrow).unwrap();

        put_secret_with_escrow(&root, &escrow, "demo", "via-escrow").unwrap();
        assert_eq!(get_secret(&root, pass, "demo").unwrap(), "via-escrow");
        assert_eq!(
            get_secret_with_escrow(&root, &escrow, "demo").unwrap(),
            "via-escrow"
        );
        assert!(put_secret_with_escrow(&root, &wrong, "demo", "nope").is_err());

        put_secret_with_escrow(&root, &escrow, "demo", "first").unwrap();
        put_secret_with_escrow(&root, &escrow, "demo", "second").unwrap();
        assert_eq!(get_secret(&root, pass, "demo").unwrap(), "second");

        put_secret(&root, pass, "daily", "after-escrow-put").unwrap();
        assert_eq!(
            get_secret(&root, pass, "daily").unwrap(),
            "after-escrow-put"
        );
        assert_eq!(get_secret(&root, pass, "demo").unwrap(), "second");
    }

    #[test]
    fn rebind_device_new_fingerprint_old_fails() {
        use crate::factors::fingerprint_from_components;
        let dir = tempdir().unwrap();
        let root = dir.path().join("vault");
        let escrow = dir.path().join("off.json");
        let pass = "rebind-passphrase-xx";
        let fp_a = fingerprint_from_components(&[b"machine-A-old"]);
        let fp_b = fingerprint_from_components(&[b"machine-B-new"]);

        init_vault_with_fingerprint(&root, pass, &escrow, Some(&fp_a)).unwrap();
        // put uses live machine fingerprint for daily unlock — so use unlock path with override
        // Store secret by reconstructing with A and sealing under PQ
        {
            let r = unlock_daily_with_fingerprint(&root, pass, Some(&fp_a)).unwrap();
            seal_named(&root, &r, "rebind-secret", "mfa-after-rebind").unwrap();
        }

        // Old binding works
        assert!(unlock_daily_with_fingerprint(&root, pass, Some(&fp_a)).is_ok());
        // New binding not yet
        assert!(unlock_daily_with_fingerprint(&root, pass, Some(&fp_b)).is_err());

        let rb = rebind_device(&root, pass, &escrow, Some(&fp_b), None).unwrap();
        assert!(rb.ok);
        assert!(!rb.drill_proven);
        assert!(!status(&root).unwrap().healthy);

        // New device binding + passphrase works
        let r = unlock_daily_with_fingerprint(&root, pass, Some(&fp_b)).unwrap();
        assert_eq!(
            open_named(&root, &r, "rebind-secret").unwrap(),
            "mfa-after-rebind"
        );

        // Old device fingerprint no longer opens with passphrase
        assert!(
            unlock_daily_with_fingerprint(&root, pass, Some(&fp_a)).is_err(),
            "old device binding must fail after rebind"
        );

        // Escrow + new device works (after we would need device confirm with fp_b)
        let r2 = reconstruct_root(
            &root,
            &[
                Confirmation::OfflineFile {
                    path: escrow.clone(),
                },
                Confirmation::Device,
            ],
            Some(&fp_b),
        )
        .unwrap();
        assert_eq!(r2.len(), 32);

        // Escrow + old device fails
        assert!(reconstruct_root(
            &root,
            &[
                Confirmation::OfflineFile {
                    path: escrow.clone(),
                },
                Confirmation::Device,
            ],
            Some(&fp_a),
        )
        .is_err());

        // Drill with escrow still needs live fp for unlock_with_escrow — use reconstruct path
        // Mark drill via meta after canary open with P+O (independent of device)
        let r3 = unlock_passphrase_and_escrow(&root, pass, &escrow).unwrap();
        let (cb, ce) = read_canary_bytes(&root).unwrap();
        let plain = open_blob(&root, &r3, &cb, CANARY_AAD, ce).unwrap();
        assert_eq!(plain.as_slice(), CANARY_PLAINTEXT.as_bytes());
    }

    const LEGACY_PASS: &str = "legacy-fixture-passphrase";
    const PRE55_PASS: &str = "pre55-sentinel-fixture-pass";

    fn pre55_sentinel_vault_copy() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pre55-sentinel-vault");
        let dir = tempdir().unwrap();
        copy_tree(&src, dir.path());
        let root = dir.path().join("vault");
        let escrow = dir.path().join("escrow.json");
        (dir, root, escrow)
    }

    fn json_files_under(root: &Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        collect_json_files(root, &mut out);
        out
    }

    fn collect_json_files(p: &Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(p).unwrap().flatten() {
            let path = e.path();
            if path.is_dir() {
                collect_json_files(&path, out);
            } else if path.extension().and_then(|s| s.to_str()) == Some("json") {
                out.push(path);
            }
        }
    }


    fn legacy_vault_copy() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/legacy-vault-v2");
        let dir = tempdir().unwrap();
        copy_tree(&src, dir.path());
        let root = dir.path().join("vault");
        let escrow = dir.path().join("escrow.json");
        (dir, root, escrow)
    }

    fn copy_tree(src: &Path, dst: &Path) {
        std::fs::create_dir_all(dst).unwrap();
        for e in std::fs::read_dir(src).unwrap().flatten() {
            let to = dst.join(e.file_name());
            if e.file_type().unwrap().is_dir() {
                copy_tree(&e.path(), &to);
            } else {
                std::fs::copy(e.path(), &to).unwrap();
            }
        }
    }

    #[test]
    fn new_vault_writes_pqseal_only() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("vault");
        let escrow = dir.path().join("off.json");
        let pass = "pqseal-new-vault-pass";
        let init = init_vault_with_fingerprint(&root, pass, &escrow, Some(b"fp-new")).unwrap();
        assert_eq!(init.seal_algorithm, PQSEAL_ALGORITHM);
        let paths = Paths::new(&root);
        assert!(paths.canary_envelope().exists() && !paths.canary().exists());
        assert!(!paths.pq_dk_wrap().exists() && !paths.pq_ek().exists());
        let r = unlock_passphrase_and_escrow(&root, pass, &escrow).unwrap();
        seal_named(&root, &r, "api.key", "v1").unwrap();
        let bytes = std::fs::read(paths.secret_envelope("api.key")).unwrap();
        assert_eq!(pqseal::detect(&bytes), Some(pqseal::VERSION));
        assert!(!paths.secret("api.key").exists());
        assert_eq!(open_named(&root, &r, "api.key").unwrap(), "v1");
        assert_eq!(list_secret_names(&root), vec!["api.key".to_string()]);
        assert!(vault_has_named_secrets(&root));
    }

    #[test]
    fn aad_binds_secret_name() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("vault");
        let escrow = dir.path().join("off.json");
        let pass = "pqseal-aad-pass";
        init_vault_with_fingerprint(&root, pass, &escrow, Some(b"fp-aad")).unwrap();
        let r = unlock_passphrase_and_escrow(&root, pass, &escrow).unwrap();
        seal_named(&root, &r, "a", "value-a").unwrap();
        seal_named(&root, &r, "b", "value-b").unwrap();
        let paths = Paths::new(&root);
        std::fs::copy(paths.secret_envelope("a"), paths.secret_envelope("b")).unwrap();
        assert!(open_named(&root, &r, "b").is_err(), "swapped blob must not open under another name");
        assert_eq!(open_named(&root, &r, "a").unwrap(), "value-a");
        let canary = std::fs::read(paths.canary_envelope()).unwrap();
        std::fs::write(paths.secret_envelope("b"), &canary).unwrap();
        assert!(open_named(&root, &r, "b").is_err(), "canary must not open as a named secret");
    }

    #[test]
    fn tampered_envelope_and_wrong_root_fail() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("vault");
        let escrow = dir.path().join("off.json");
        let pass = "pqseal-tamper-pass";
        init_vault_with_fingerprint(&root, pass, &escrow, Some(b"fp-t")).unwrap();
        let r = unlock_passphrase_and_escrow(&root, pass, &escrow).unwrap();
        seal_named(&root, &r, "t", "tamper-me").unwrap();
        let p = Paths::new(&root).secret_envelope("t");
        let good = std::fs::read(&p).unwrap();
        let mut bad = good.clone();
        let last = bad.len() - 1;
        bad[last] ^= 1;
        std::fs::write(&p, &bad).unwrap();
        assert!(open_named(&root, &r, "t").is_err());
        std::fs::write(&p, &good).unwrap();
        let wrong_r = generate_root();
        assert!(open_named(&root, &wrong_r, "t").is_err());
        assert_eq!(open_named(&root, &r, "t").unwrap(), "tamper-me");
    }

    #[test]
    fn legacy_fixture_opens_with_old_path() {
        let (_dir, root, escrow) = legacy_vault_copy();
        let r = unlock_passphrase_and_escrow(&root, LEGACY_PASS, &escrow).unwrap();
        assert_eq!(open_named(&root, &r, "alpha").unwrap(), "legacy-value-alpha");
        assert_eq!(open_named(&root, &r, "beta.token").unwrap(), "legacy-value-beta");
        let (cb, ce) = read_canary_bytes(&root).unwrap();
        let canary = open_blob(&root, &r, &cb, CANARY_AAD, ce).unwrap();
        assert_eq!(canary.as_slice(), CANARY_PLAINTEXT.as_bytes());
        assert!(!Paths::new(&root).secret_envelope("alpha").exists(), "reads must not migrate");
    }

    #[test]
    fn pre55_sentinel_binary_vault_loads_and_reconstructs() {
        let (_dir, root, escrow) = pre55_sentinel_vault_copy();
        let paths = Paths::new(&root);
        assert!(!root.join("shares").join("knowledge.sealed.json").exists());
        let meta = read_meta(&root).unwrap().expect("meta");
        assert_eq!(
            meta.factors,
            vec!["passphrase".to_string(), "offline".into(), "device".into()]
        );
        let device: serde_json::Value =
            serde_json::from_slice(&std::fs::read(paths.device_blob()).unwrap()).unwrap();
        assert_eq!(device["role"].as_str(), Some("device"));
        for e in json_files_under(&root) {
            let lower = std::fs::read_to_string(&e).unwrap().to_ascii_lowercase();
            assert!(
                !lower.contains("knowledge"),
                "knowledge must not appear in {}",
                e.display()
            );
            assert!(
                !lower.contains("publicip") && !lower.contains("public_ip"),
                "public IP must not appear in {}",
                e.display()
            );
            assert!(
                !lower.contains("geoip") && !lower.contains("geo_ip"),
                "geoip must not appear in {}",
                e.display()
            );
        }
        // Passphrase + escrow only: the device blob is bound to the machine that ran the old binary.
        let r = unlock_passphrase_and_escrow(&root, PRE55_PASS, &escrow).unwrap();
        assert_eq!(open_named(&root, &r, "alpha").unwrap(), "pre55-secret-value");
    }

    #[test]
    fn legacy_reseals_on_next_write_then_opens_with_new_path() {
        let (_dir, root, escrow) = legacy_vault_copy();
        let paths = Paths::new(&root);
        let r = unlock_passphrase_and_escrow(&root, LEGACY_PASS, &escrow).unwrap();
        let legacy_alpha = std::fs::read(paths.secret("alpha")).unwrap();

        seal_named(&root, &r, "gamma", "fresh-value").unwrap();

        for name in ["alpha", "beta.token", "gamma"] {
            assert!(!paths.secret(name).exists(), "{name} legacy file should be gone");
            let bytes = std::fs::read(paths.secret_envelope(name)).unwrap();
            assert_eq!(pqseal::detect(&bytes), Some(pqseal::VERSION), "{name}");
        }
        assert!(paths.canary_envelope().exists() && !paths.canary().exists());
        assert!(paths.pq_dk_wrap().exists(), "legacy ML-KEM key kept to open old backups");
        assert_eq!(read_meta(&root).unwrap().unwrap().seal_algorithm, PQSEAL_ALGORITHM);

        assert_eq!(open_named(&root, &r, "alpha").unwrap(), "legacy-value-alpha");
        assert_eq!(open_named(&root, &r, "beta.token").unwrap(), "legacy-value-beta");
        assert_eq!(open_named(&root, &r, "gamma").unwrap(), "fresh-value");
        assert_eq!(
            list_secret_names(&root),
            vec!["alpha".to_string(), "beta.token".to_string(), "gamma".to_string()]
        );

        let envelope = std::fs::read(paths.secret_envelope("alpha")).unwrap();
        assert!(serde_json::from_slice::<Sealed>(&envelope).is_err(), "v1 envelope never parses as legacy");

        std::fs::write(paths.secret("alpha"), &legacy_alpha).unwrap();
        assert_eq!(open_named(&root, &r, "alpha").unwrap(), "legacy-value-alpha", "envelope wins over a stale legacy copy");
        std::fs::remove_file(paths.secret_envelope("alpha")).unwrap();
        assert_eq!(open_named(&root, &r, "alpha").unwrap(), "legacy-value-alpha", "restored legacy backup still opens");
        seal_named(&root, &r, "delta", "another").unwrap();
        assert!(!paths.secret("alpha").exists() && paths.secret_envelope("alpha").exists());

        let dr = recover_with_confirmations(
            &root,
            &[
                Confirmation::Passphrase(LEGACY_PASS.into()),
                Confirmation::OfflineFile { path: escrow.clone() },
            ],
            None,
        )
        .unwrap();
        let (cb, ce) = read_canary_bytes(&root).unwrap();
        let canary = open_blob(&root, &dr, &cb, CANARY_AAD, ce).unwrap();
        assert_eq!(canary.as_slice(), CANARY_PLAINTEXT.as_bytes());
    }

    #[test]
    fn reseal_keeps_unreadable_legacy_blob() {
        let (_dir, root, escrow) = legacy_vault_copy();
        let paths = Paths::new(&root);
        std::fs::write(paths.secret("broken"), br#"{"v":2,"algorithm":"x","kemCt":"","nonce":"","ct":""}"#).unwrap();
        let r = unlock_passphrase_and_escrow(&root, LEGACY_PASS, &escrow).unwrap();
        seal_named(&root, &r, "gamma", "fresh-value").unwrap();
        assert!(paths.secret("broken").exists(), "a blob that cannot be resealed is never dropped");
        assert!(!paths.secret_envelope("broken").exists());
        assert_ne!(read_meta(&root).unwrap().unwrap().seal_algorithm, PQSEAL_ALGORITHM);
        assert_eq!(open_named(&root, &r, "alpha").unwrap(), "legacy-value-alpha");
    }

    #[test]
    fn rebind_keeps_xwing_key_reachable() {
        let (_dir, root, escrow) = legacy_vault_copy();
        let r = unlock_passphrase_and_escrow(&root, LEGACY_PASS, &escrow).unwrap();
        seal_named(&root, &r, "gamma", "fresh-value").unwrap();
        rebind_device(&root, LEGACY_PASS, &escrow, Some(b"fp-after-rebind"), None).unwrap();
        let r2 = unlock_daily_with_fingerprint(&root, LEGACY_PASS, Some(b"fp-after-rebind")).unwrap();
        assert_eq!(open_named(&root, &r2, "alpha").unwrap(), "legacy-value-alpha");
        assert_eq!(open_named(&root, &r2, "gamma").unwrap(), "fresh-value");
    }

    #[test]
    fn xwing_key_is_derived_from_root_only() {
        let r: Vec<u8> = (0u8..32).collect();
        let sk = xwing_key(&r).unwrap();
        assert_eq!(
            hex::encode(sk.as_bytes()),
            "a7ef3c66b53de252e8b8144cda24a21527f2072b4cc3ee4808468c8e036fe426"
        );
        assert_ne!(sk.as_bytes().as_slice(), r.as_slice());
        assert_eq!(xwing_key(&r).unwrap().as_bytes(), sk.as_bytes());
        let mut other = r.clone();
        other[0] ^= 1;
        assert_ne!(xwing_key(&other).unwrap().as_bytes(), sk.as_bytes());
        assert!(xwing_key(&r[..31]).is_err());
    }

    #[test]
    fn losing_key_files_never_breaks_or_remints() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("vault");
        let escrow = dir.path().join("off.json");
        let pass = "pqseal-lost-files-pass";
        init_vault_with_fingerprint(&root, pass, &escrow, Some(b"fp-lost")).unwrap();
        let r = unlock_passphrase_and_escrow(&root, pass, &escrow).unwrap();
        seal_named(&root, &r, "kept", "still-here").unwrap();
        assert_eq!(std::fs::read_dir(root.join("pq")).unwrap().count(), 0, "no key file is stored");

        std::fs::remove_dir_all(root.join("pq")).unwrap();
        std::fs::create_dir_all(root.join("pq")).unwrap();
        std::fs::write(root.join("pq/x-wing.seed.wrap.json"), b"stale file from an unmerged build").unwrap();
        let r2 = unlock_passphrase_and_escrow(&root, pass, &escrow).unwrap();
        assert_eq!(open_named(&root, &r2, "kept").unwrap(), "still-here");
        seal_named(&root, &r2, "later", "also-fine").unwrap();
        assert_eq!(open_named(&root, &r2, "kept").unwrap(), "still-here");
        assert_eq!(open_named(&root, &r2, "later").unwrap(), "also-fine");
        let (cb, ce) = read_canary_bytes(&root).unwrap();
        let canary = open_blob(&root, &r2, &cb, CANARY_AAD, ce).unwrap();
        assert_eq!(canary.as_slice(), CANARY_PLAINTEXT.as_bytes());
    }

    #[test]
    fn migrated_vault_opens_without_legacy_pq_files() {
        let (_dir, root, escrow) = legacy_vault_copy();
        let r = unlock_passphrase_and_escrow(&root, LEGACY_PASS, &escrow).unwrap();
        seal_named(&root, &r, "gamma", "fresh-value").unwrap();
        std::fs::remove_dir_all(root.join("pq")).unwrap();
        assert_eq!(open_named(&root, &r, "alpha").unwrap(), "legacy-value-alpha");
        assert_eq!(open_named(&root, &r, "gamma").unwrap(), "fresh-value");
        seal_named(&root, &r, "delta", "after-removal").unwrap();
        assert_eq!(open_named(&root, &r, "alpha").unwrap(), "legacy-value-alpha");
    }

    #[test]
    fn envelope_paths_require_pqs_magic() {
        let (_dir, root, escrow) = legacy_vault_copy();
        let paths = Paths::new(&root);
        let r = unlock_passphrase_and_escrow(&root, LEGACY_PASS, &escrow).unwrap();
        let ek_file: serde_json::Value =
            serde_json::from_slice(&std::fs::read(paths.pq_ek()).unwrap()).unwrap();
        let ek = B64.decode(ek_file["encapsulationKey"].as_str().unwrap()).unwrap();
        let forged = crate::crypto::seal_hybrid(&ek, b"attacker-value").unwrap();
        let forged_json = serde_json::to_vec(&forged).unwrap();

        std::fs::write(paths.secret_envelope("alpha"), &forged_json).unwrap();
        assert!(open_named(&root, &r, "alpha").is_err(), "forged legacy JSON at NAME.pqs must be refused");
        std::fs::write(paths.secret_envelope("fresh"), &forged_json).unwrap();
        assert!(open_named(&root, &r, "fresh").is_err());
        assert!(seal_named(&root, &r, "other", "x").is_ok());
        assert!(open_named(&root, &r, "alpha").is_err(), "still refused after a write");
        assert!(paths.secret("alpha").exists(), "legacy original is kept while the envelope is bad");

        std::fs::write(paths.canary_envelope(), &forged_json).unwrap();
        assert!(recover_without_passphrase(&root, &escrow).is_err());
        let (cb, ce) = read_canary_bytes(&root).unwrap();
        assert!(ce);
        assert!(open_blob(&root, &r, &cb, CANARY_AAD, ce).is_err());
    }

    #[test]
    fn envelope_bytes_at_legacy_path_are_refused() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("vault");
        let escrow = dir.path().join("off.json");
        let pass = "pqseal-legacy-path-pass";
        init_vault_with_fingerprint(&root, pass, &escrow, Some(b"fp-lp")).unwrap();
        let r = unlock_passphrase_and_escrow(&root, pass, &escrow).unwrap();
        seal_named(&root, &r, "a", "value-a").unwrap();
        let paths = Paths::new(&root);
        let env = std::fs::read(paths.secret_envelope("a")).unwrap();
        std::fs::remove_file(paths.secret_envelope("a")).unwrap();
        std::fs::write(paths.secret("a"), &env).unwrap();
        assert!(open_named(&root, &r, "a").is_err());
    }

    #[test]
    fn stale_legacy_file_next_to_valid_envelope_is_removed_on_write() {
        let (_dir, root, escrow) = legacy_vault_copy();
        let paths = Paths::new(&root);
        let r = unlock_passphrase_and_escrow(&root, LEGACY_PASS, &escrow).unwrap();
        let legacy_alpha = std::fs::read(paths.secret("alpha")).unwrap();
        seal_named(&root, &r, "gamma", "fresh-value").unwrap();
        std::fs::write(paths.secret("alpha"), &legacy_alpha).unwrap();
        seal_named(&root, &r, "delta", "next").unwrap();
        assert!(!paths.secret("alpha").exists());
        assert_eq!(open_named(&root, &r, "alpha").unwrap(), "legacy-value-alpha");
    }

    #[test]
    fn corrupt_envelope_keeps_legacy_file() {
        let (_dir, root, escrow) = legacy_vault_copy();
        let paths = Paths::new(&root);
        let r = unlock_passphrase_and_escrow(&root, LEGACY_PASS, &escrow).unwrap();
        let mut junk = b"PQS\x01".to_vec();
        junk.extend_from_slice(&[0u8; 1200]);
        std::fs::write(paths.secret_envelope("alpha"), &junk).unwrap();
        seal_named(&root, &r, "gamma", "fresh-value").unwrap();
        assert!(paths.secret("alpha").exists(), "legacy copy is never dropped for a bad envelope");
        assert_ne!(read_meta(&root).unwrap().unwrap().seal_algorithm, PQSEAL_ALGORITHM);
    }
}
