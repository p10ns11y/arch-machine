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
    generate_pq_keypair, generate_root, open_hybrid, open_under_root, seal_hybrid, seal_under_root,
    shamir_combine, shamir_split, unwrap_with_passphrase, wrap_with_passphrase, ShareJson,
    CANARY_PLAINTEXT, HYBRID_ALGORITHM,
};
use crate::factors::{
    machine_fingerprint, reject_sole_yubi_factor, release_shares_from_confirmations,
    seal_share_for_device, Confirmation, FactorError,
};
// Yubi enroll uses seal_share_for_device + machine_fingerprint above.
use crate::store::{
    default_escrow_pending_path, ensure_root, escrow_pending_warning, read_canary, read_device_blob,
    read_meta, read_passphrase_wrap, read_pq_dk_wrap, read_pq_ek, read_secret, read_yubi_blob,
    same_escrow_path, sync_escrow_pending_stale_flag, write_canary, write_device_blob,
    write_escrow_to_path,
    write_meta, write_passphrase_wrap, write_pq_dk_wrap, write_pq_ek, write_secret, write_yubi_blob,
    yubi_blob_exists, Meta, StoreError,
};
use crate::yubi::{open_yubi_share_with_backend, seal_share_for_yubi, YubiChallenge, YubiError};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde::Serialize;
use std::path::Path;
use thiserror::Error;

/// Simple protocol: need any 2 of 3 enrolled factors.
pub const DEFAULT_K: u8 = 2;
pub const DEFAULT_N: u8 = 3;
/// Meta schema for simple vaults.
pub const META_VERSION: u32 = 4;

#[derive(Debug, Error)]
pub enum CeremonyError {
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
pub struct EnrollYubiResult {
    pub ok: bool,
    pub k: u8,
    pub n: u8,
    pub slot: u8,
    pub factors: Vec<&'static str>,
    pub model: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InitResult {
    pub k: u8,
    pub n: u8,
    pub drill_proven: bool,
    pub seal_algorithm: String,
    pub factors: Vec<&'static str>,
    pub model: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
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
pub struct DrillResult {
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

fn pq_seed_from_root(root_path: &Path, r: &[u8]) -> Result<Vec<u8>, CeremonyError> {
    let wrap = read_pq_dk_wrap(root_path)?;
    Ok(open_under_root(r, &wrap)?)
}

fn ek_bytes(root_path: &Path) -> Result<Vec<u8>, CeremonyError> {
    let ek = read_pq_ek(root_path)?;
    B64.decode(&ek.encapsulation_key)
        .map_err(|e| CeremonyError::Msg(format!("ek b64: {e}")))
}

/// Init simple vault: k=2 n=3 (passphrase, offline, device). No knowledge factor.
pub fn init_vault(
    root: &Path,
    passphrase: &str,
    escrow_path: &Path,
) -> Result<InitResult, CeremonyError> {
    init_vault_with_fingerprint(root, passphrase, escrow_path, None)
}

/// Init with optional device fingerprint override (tests / rebind simulation).
pub fn init_vault_with_fingerprint(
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

    let (pq_seed, pq_ek) = generate_pq_keypair();
    write_pq_ek(root, &B64.encode(&pq_ek), HYBRID_ALGORITHM)?;
    write_pq_dk_wrap(root, &seal_under_root(&r, &pq_seed)?)?;

    let canary = seal_hybrid(&pq_ek, CANARY_PLAINTEXT.as_bytes())?;
    write_canary(root, &canary)?;

    let mut meta = Meta {
        version: META_VERSION,
        k,
        n,
        drill_proven: false,
        created_at: now_secs(),
        kdf: "scrypt".into(),
        seal_algorithm: HYBRID_ALGORITHM.into(),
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
        seal_algorithm: HYBRID_ALGORITHM.into(),
        factors: vec!["passphrase", "offline", "device"],
        model: "any-2-of-3",
    })
}

/// Floor k so disk cannot weaken policy below protocol default for this vault shape.
pub fn effective_threshold(meta_k: u8, meta_n: u8) -> Result<u8, CeremonyError> {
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
        None,
        device_blob.as_ref(),
        None, // knowledge unused in simple model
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
pub fn unlock_yubi_device(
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
pub fn unlock_yubi_escrow(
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

/// Strong path: YubiKey + passphrase.
pub fn unlock_yubi_passphrase(
    root: &Path,
    passphrase: &str,
    backend: &dyn YubiChallenge,
) -> Result<Vec<u8>, CeremonyError> {
    refuse_yubi_mock_with_secrets(root)?;
    let response = yubi_response_for_root(root, backend)?;
    reconstruct_root(
        root,
        &[
            Confirmation::YubiKey { response },
            Confirmation::Passphrase(passphrase.into()),
        ],
        None,
    )
}

/// Enroll YubiKey as 4th share; re-split k=2 n=4. Requires passphrase + rewrite of offline escrow.
pub fn enroll_yubikey(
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
pub fn model_label(yubi_enrolled: bool) -> &'static str {
    if yubi_enrolled {
        "any-2-of-4-strong-yubi"
    } else {
        "any-2-of-3"
    }
}

/// True if vault already has at least one named sealed secret (not just canary).
pub fn vault_has_named_secrets(root: &Path) -> bool {
    let dir = root.join("secrets");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return false;
    };
    rd.flatten().any(|e| {
        e.path()
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.ends_with(".sealed.json"))
            .unwrap_or(false)
    })
}

/// Refuse mock YubiKey backend when the vault already holds real secrets.
/// Override for intentional CI: `KEEPER_ALLOW_YUBI_MOCK=1`.
pub fn refuse_yubi_mock_with_secrets(root: &Path) -> Result<(), CeremonyError> {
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
pub fn unlock_daily(root: &Path, passphrase: &str) -> Result<Vec<u8>, CeremonyError> {
    unlock_daily_with_fingerprint(root, passphrase, None)
}

/// Daily unlock with optional device fingerprint override (tests / rebind).
pub fn unlock_daily_with_fingerprint(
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
pub fn unlock_with_escrow(root: &Path, escrow_path: &Path) -> Result<Vec<u8>, CeremonyError> {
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
pub fn unlock_passphrase_and_escrow(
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
    let seed = pq_seed_from_root(root, r)?;
    let sealed = read_secret(root, name)?;
    let plain = open_hybrid(&seed, &sealed)?;
    Ok(String::from_utf8(plain).map_err(|e| CeremonyError::Msg(e.to_string()))?)
}

fn seal_named(root: &Path, r: &[u8], name: &str, value: &str) -> Result<(), CeremonyError> {
    let _seed = pq_seed_from_root(root, r)?;
    let ek = ek_bytes(root)?;
    let sealed = seal_hybrid(&ek, value.as_bytes())?;
    write_secret(root, name, &sealed)?;
    Ok(())
}

pub fn put_secret(root: &Path, passphrase: &str, name: &str, value: &str) -> Result<(), CeremonyError> {
    let r = unlock_daily(root, passphrase)?;
    seal_named(root, &r, name, value)
}

/// Get via daily path (passphrase + device).
pub fn get_secret(root: &Path, passphrase: &str, name: &str) -> Result<String, CeremonyError> {
    let r = unlock_daily(root, passphrase)?;
    open_named(root, &r, name)
}

/// List named sealed secrets (no unlock).
pub fn list_secret_names(root: &Path) -> Result<Vec<String>, CeremonyError> {
    let dir = root.join("secrets");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Ok(vec![]);
    };
    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().into_string().ok()?;
            n.strip_suffix(".sealed.json").map(|s| s.to_string())
        })
        .collect();
    names.sort();
    Ok(names)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PassphraseChangeResult {
    pub ok: bool,
    pub path: &'static str,
    pub escrow_rewritten: bool,
    pub secrets_intact: bool,
    pub hint: &'static str,
}

/// Change passphrase **without re-splitting root** (secrets stay under same PQ seals).
/// Needs current passphrase + this device (daily path). Escrow unchanged.
pub fn change_passphrase(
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
pub fn reset_passphrase_with_escrow(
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
pub fn get_secret_with_escrow(
    root: &Path,
    escrow_path: &Path,
    name: &str,
) -> Result<String, CeremonyError> {
    let r = unlock_with_escrow(root, escrow_path)?;
    open_named(root, &r, name)
}

/// Put without passphrase: offline escrow + device (same as recover path).
pub fn put_secret_with_escrow(
    root: &Path,
    escrow_path: &Path,
    name: &str,
    value: &str,
) -> Result<(), CeremonyError> {
    let r = unlock_with_escrow(root, escrow_path)?;
    seal_named(root, &r, name, value)
}

/// Get via strong path: YubiKey + device.
pub fn get_secret_yubi_device(
    root: &Path,
    name: &str,
    backend: &dyn YubiChallenge,
) -> Result<String, CeremonyError> {
    let r = unlock_yubi_device(root, backend)?;
    open_named(root, &r, name)
}

/// Get via strong path: YubiKey + escrow.
pub fn get_secret_yubi_escrow(
    root: &Path,
    escrow_path: &Path,
    name: &str,
    backend: &dyn YubiChallenge,
) -> Result<String, CeremonyError> {
    let r = unlock_yubi_escrow(root, escrow_path, backend)?;
    open_named(root, &r, name)
}

/// Attempt unlock with **only** YubiKey (must fail for k=2).
pub fn try_unlock_yubi_only(
    root: &Path,
    backend: &dyn YubiChallenge,
) -> Result<Vec<u8>, CeremonyError> {
    let response = yubi_response_for_root(root, backend)?;
    reconstruct_root(root, &[Confirmation::YubiKey { response }], None)
}

fn status_warnings(root: &Path, stale: bool) -> Vec<String> {
    escrow_pending_warning(root, stale).into_iter().collect()
}

pub fn status(root: &Path) -> Result<Status, CeremonyError> {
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
pub fn recover_without_passphrase(
    root: &Path,
    escrow_path: &Path,
) -> Result<DrillResult, CeremonyError> {
    let mut meta = read_meta(root)?.ok_or_else(|| CeremonyError::Msg("drill: no vault".into()))?;
    let r = unlock_with_escrow(root, escrow_path)?;
    let seed = pq_seed_from_root(root, &r)?;
    let canary = read_canary(root)?;
    let plain = open_hybrid(&seed, &canary)?;
    if plain != CANARY_PLAINTEXT.as_bytes() {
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

pub fn drill(root: &Path, escrow_path: &Path) -> Result<DrillResult, CeremonyError> {
    recover_without_passphrase(root, escrow_path)
}

pub fn recover_with_confirmations(
    root: &Path,
    confirmations: &[Confirmation],
    fingerprint_override: Option<&[u8]>,
) -> Result<Vec<u8>, CeremonyError> {
    reconstruct_root(root, confirmations, fingerprint_override)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RebindResult {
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
pub fn rebind_device(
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
    fn public_ip_cannot_unlock() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("vault");
        let escrow = dir.path().join("off.json");
        init_vault(&root, "pass-cccc", &escrow).unwrap();
        let err = recover_with_confirmations(
            &root,
            &[
                Confirmation::OfflineFile {
                    path: escrow.clone(),
                },
                Confirmation::PublicIp("203.0.113.9".into()),
            ],
            None,
        );
        assert!(matches!(
            err,
            Err(CeremonyError::Factor(FactorError::IpTrustForbidden))
        ));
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
            let ek = ek_bytes(&root).unwrap();
            let sealed = seal_hybrid(&ek, b"mfa-after-rebind").unwrap();
            write_secret(&root, "demo", &sealed).unwrap();
            let _ = r;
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
            open_named(&root, &r, "demo").unwrap(),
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
        let seed = pq_seed_from_root(&root, &r3).unwrap();
        let canary = read_canary(&root).unwrap();
        let plain = open_hybrid(&seed, &canary).unwrap();
        assert_eq!(plain, CANARY_PLAINTEXT.as_bytes());
    }
}
