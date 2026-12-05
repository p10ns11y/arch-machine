//! Filesystem layout for keeper data root.

use crate::crypto::{PassphraseWrap, RootWrapped, Sealed, ShareJson};
use crate::factors::SealedShareBlob;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Msg(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Meta {
    pub version: u32,
    pub k: u8,
    pub n: u8,
    pub drill_proven: bool,
    pub created_at: String,
    pub kdf: String,
    /// Hybrid PQ algorithm for sealed secrets.
    pub seal_algorithm: String,
    /// Enrolled factor roles (e.g. passphrase, offline, device, knowledge).
    #[serde(default)]
    pub factors: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_drill_at: Option<String>,
}

pub struct Paths {
    pub root: PathBuf,
}

impl Paths {
    pub fn new(root: impl AsRef<Path>) -> Self {
        Self {
            root: root.as_ref().to_path_buf(),
        }
    }

    pub fn meta(&self) -> PathBuf {
        self.root.join("meta.json")
    }
    pub fn passphrase_wrap(&self) -> PathBuf {
        self.root.join("shares").join("passphrase.wrap.json")
    }
    pub fn device_blob(&self) -> PathBuf {
        self.root.join("shares").join("device.sealed.json")
    }
    pub fn knowledge_blob(&self) -> PathBuf {
        self.root.join("shares").join("knowledge.sealed.json")
    }
    pub fn yubi_blob(&self) -> PathBuf {
        self.root.join("shares").join("yubikey.sealed.json")
    }
    pub fn canary(&self) -> PathBuf {
        self.root.join("canary.sealed.json")
    }
    pub fn canary_envelope(&self) -> PathBuf {
        self.root.join("canary.pqs")
    }
    pub fn pq_ek(&self) -> PathBuf {
        self.root.join("pq").join("encapsulation.key.json")
    }
    pub fn pq_dk_wrap(&self) -> PathBuf {
        self.root.join("pq").join("decapsulation.seed.wrap.json")
    }
    pub fn xwing_sk_wrap(&self) -> PathBuf {
        self.root.join("pq").join("x-wing.seed.wrap.json")
    }
    pub fn secret_envelope(&self, name: &str) -> PathBuf {
        self.root.join("secrets").join(format!("{name}.pqs"))
    }
    pub fn secret(&self, name: &str) -> PathBuf {
        self.root
            .join("secrets")
            .join(format!("{name}.sealed.json"))
    }
}

pub fn ensure_root(root: &Path) -> Result<(), StoreError> {
    fs::create_dir_all(root.join("shares"))?;
    fs::create_dir_all(root.join("secrets"))?;
    fs::create_dir_all(root.join("pq"))?;
    Ok(())
}

pub fn sanitize_name(name: &str) -> Result<(), StoreError> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '@' | '+' | '-'))
    {
        return Err(StoreError::Msg(
            "secret name must be alphanumeric plus . _ @ + -".into(),
        ));
    }
    Ok(())
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), StoreError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let data = serde_json::to_vec_pretty(value)?;
    fs::write(path, data)?;
    // best-effort mode on unix
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, StoreError> {
    let data = fs::read_to_string(path)?;
    Ok(serde_json::from_str(&data)?)
}

pub fn read_meta(root: &Path) -> Result<Option<Meta>, StoreError> {
    let p = Paths::new(root).meta();
    if !p.exists() {
        return Ok(None);
    }
    Ok(Some(read_json(&p)?))
}

pub fn write_meta(root: &Path, meta: &Meta) -> Result<(), StoreError> {
    write_json(&Paths::new(root).meta(), meta)
}

pub fn write_passphrase_wrap(root: &Path, w: &PassphraseWrap) -> Result<(), StoreError> {
    write_json(&Paths::new(root).passphrase_wrap(), w)
}

pub fn read_passphrase_wrap(root: &Path) -> Result<PassphraseWrap, StoreError> {
    read_json(&Paths::new(root).passphrase_wrap())
}

pub fn write_device_blob(root: &Path, s: &SealedShareBlob) -> Result<(), StoreError> {
    write_json(&Paths::new(root).device_blob(), s)
}

pub fn read_device_blob(root: &Path) -> Result<SealedShareBlob, StoreError> {
    read_json(&Paths::new(root).device_blob())
}

pub fn write_knowledge_blob(root: &Path, s: &SealedShareBlob) -> Result<(), StoreError> {
    write_json(&Paths::new(root).knowledge_blob(), s)
}

pub fn read_knowledge_blob(root: &Path) -> Result<SealedShareBlob, StoreError> {
    read_json(&Paths::new(root).knowledge_blob())
}

pub fn write_yubi_blob(root: &Path, s: &crate::yubi::YubiShareBlob) -> Result<(), StoreError> {
    write_json(&Paths::new(root).yubi_blob(), s)
}

pub fn read_yubi_blob(root: &Path) -> Result<crate::yubi::YubiShareBlob, StoreError> {
    read_json(&Paths::new(root).yubi_blob())
}

pub fn yubi_blob_exists(root: &Path) -> bool {
    Paths::new(root).yubi_blob().exists()
}

pub fn write_canary(root: &Path, s: &Sealed) -> Result<(), StoreError> {
    write_json(&Paths::new(root).canary(), s)
}

pub fn read_canary(root: &Path) -> Result<Sealed, StoreError> {
    read_json(&Paths::new(root).canary())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PqEncapsulationKey {
    pub algorithm: String,
    pub encapsulation_key: String,
}

pub fn write_pq_ek(root: &Path, ek_b64: &str, algorithm: &str) -> Result<(), StoreError> {
    write_json(
        &Paths::new(root).pq_ek(),
        &PqEncapsulationKey {
            algorithm: algorithm.into(),
            encapsulation_key: ek_b64.into(),
        },
    )
}

pub fn read_pq_ek(root: &Path) -> Result<PqEncapsulationKey, StoreError> {
    read_json(&Paths::new(root).pq_ek())
}

pub fn write_pq_dk_wrap(root: &Path, w: &RootWrapped) -> Result<(), StoreError> {
    write_json(&Paths::new(root).pq_dk_wrap(), w)
}

pub fn read_pq_dk_wrap(root: &Path) -> Result<RootWrapped, StoreError> {
    read_json(&Paths::new(root).pq_dk_wrap())
}

pub fn write_xwing_sk_wrap(root: &Path, w: &RootWrapped) -> Result<(), StoreError> {
    let data = serde_json::to_vec_pretty(w)?;
    write_bytes_inner(&Paths::new(root).xwing_sk_wrap(), &data, false)
}

pub fn read_xwing_sk_wrap(root: &Path) -> Result<Option<RootWrapped>, StoreError> {
    let p = Paths::new(root).xwing_sk_wrap();
    if !p.exists() {
        return Ok(None);
    }
    Ok(Some(read_json(&p)?))
}

pub fn write_bytes_atomic(path: &Path, data: &[u8]) -> Result<(), StoreError> {
    write_bytes_inner(path, data, true)
}

fn write_bytes_inner(path: &Path, data: &[u8], replace: bool) -> Result<(), StoreError> {
    use std::io::Write;
    let parent = path
        .parent()
        .ok_or_else(|| StoreError::Msg("path has no parent".into()))?;
    fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| StoreError::Msg("bad file name".into()))?;
    let tmp = parent.join(format!(".{file_name}.tmp-{}", std::process::id()));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let _ = fs::remove_file(&tmp);
    let result = (|| -> Result<(), StoreError> {
        let mut f = opts.open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        if replace {
            fs::rename(&tmp, path)?;
        } else {
            match fs::hard_link(&tmp, path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
            fs::remove_file(&tmp)?;
        }
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

pub fn write_secret_envelope(root: &Path, name: &str, envelope: &[u8]) -> Result<(), StoreError> {
    sanitize_name(name)?;
    write_bytes_atomic(&Paths::new(root).secret_envelope(name), envelope)
}

pub fn read_secret_bytes(root: &Path, name: &str) -> Result<Vec<u8>, StoreError> {
    sanitize_name(name)?;
    let p = Paths::new(root);
    let envelope = p.secret_envelope(name);
    if envelope.exists() {
        return Ok(fs::read(envelope)?);
    }
    Ok(fs::read(p.secret(name))?)
}

pub fn read_canary_bytes(root: &Path) -> Result<Vec<u8>, StoreError> {
    let p = Paths::new(root);
    let envelope = p.canary_envelope();
    if envelope.exists() {
        return Ok(fs::read(envelope)?);
    }
    Ok(fs::read(p.canary())?)
}

pub fn write_secret(root: &Path, name: &str, s: &Sealed) -> Result<(), StoreError> {
    sanitize_name(name)?;
    write_json(&Paths::new(root).secret(name), s)
}

pub fn read_secret(root: &Path, name: &str) -> Result<Sealed, StoreError> {
    sanitize_name(name)?;
    read_json(&Paths::new(root).secret(name))
}

/// Loop default / USB staging path under the vault root.
pub fn default_escrow_pending_path(root: &Path) -> PathBuf {
    root.join("escrow-PENDING-copy-to-usb.json")
}

/// Fail fast with a clear operator message before prompting for secrets.
pub fn require_escrow_exists(path: &Path) -> Result<(), StoreError> {
    if path.is_file() {
        Ok(())
    } else {
        Err(StoreError::Msg(format!(
            "escrow file not found: {}",
            path.display()
        )))
    }
}

pub fn write_escrow(path: &Path, s: &ShareJson) -> Result<(), StoreError> {
    write_json(path, s)
}

/// Write escrow to the operator path and mirror to the vault-root PENDING staging file.
pub fn write_escrow_with_pending_mirror(
    root: &Path,
    escrow_path: &Path,
    s: &ShareJson,
) -> Result<(), StoreError> {
    write_escrow(escrow_path, s)?;
    let pending = default_escrow_pending_path(root);
    if pending != escrow_path {
        write_escrow(&pending, s)?;
    }
    Ok(())
}

pub fn read_escrow(path: &Path) -> Result<ShareJson, StoreError> {
    require_escrow_exists(path)?;
    read_json(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_replaces_and_create_once_keeps_first() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("pq").join("blob");
        write_bytes_atomic(&p, b"one").unwrap();
        write_bytes_atomic(&p, b"two").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two");
        let q = dir.path().join("once");
        write_bytes_inner(&q, b"first", false).unwrap();
        write_bytes_inner(&q, b"second", false).unwrap();
        assert_eq!(fs::read(&q).unwrap(), b"first");
        let leftovers: Vec<_> = fs::read_dir(dir.path().join("pq")).unwrap().flatten().collect();
        assert_eq!(leftovers.len(), 1, "no temp files left behind");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
}
