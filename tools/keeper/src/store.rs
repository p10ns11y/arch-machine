//! Filesystem layout for keeper data root.

use crate::crypto::{PassphraseWrap, RootWrapped, ShareJson};
use crate::factors::SealedShareBlob;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub(crate) enum StoreError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Msg(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Meta {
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
    /// Set when a re-split wrote a distinct `--escrow` while a vault-root
    /// PENDING file was already on disk. The leftover file is not rewritten.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escrow_pending_stale: Option<bool>,
}

pub(crate) struct Paths {
    pub root: PathBuf,
}

impl Paths {
    pub(crate) fn new(root: impl AsRef<Path>) -> Self {
        Self {
            root: root.as_ref().to_path_buf(),
        }
    }

    pub(crate) fn meta(&self) -> PathBuf {
        self.root.join("meta.json")
    }
    pub(crate) fn passphrase_wrap(&self) -> PathBuf {
        self.root.join("shares").join("passphrase.wrap.json")
    }
    pub(crate) fn device_blob(&self) -> PathBuf {
        self.root.join("shares").join("device.sealed.json")
    }
    pub(crate) fn yubi_blob(&self) -> PathBuf {
        self.root.join("shares").join("yubikey.sealed.json")
    }
    pub(crate) fn canary(&self) -> PathBuf {
        self.root.join("canary.sealed.json")
    }
    pub(crate) fn canary_envelope(&self) -> PathBuf {
        self.root.join("canary.pqs")
    }
    #[cfg(test)]
    pub(crate) fn pq_ek(&self) -> PathBuf {
        self.root.join("pq").join("encapsulation.key.json")
    }
    pub(crate) fn pq_dk_wrap(&self) -> PathBuf {
        self.root.join("pq").join("decapsulation.seed.wrap.json")
    }
    pub(crate) fn secret_envelope(&self, name: &str) -> PathBuf {
        self.root.join("secrets").join(format!("{name}.pqs"))
    }
    pub(crate) fn secret(&self, name: &str) -> PathBuf {
        self.root
            .join("secrets")
            .join(format!("{name}.sealed.json"))
    }
}

pub(crate) fn ensure_root(root: &Path) -> Result<(), StoreError> {
    fs::create_dir_all(root.join("shares"))?;
    fs::create_dir_all(root.join("secrets"))?;
    fs::create_dir_all(root.join("pq"))?;
    Ok(())
}

pub(crate) fn sanitize_name(name: &str) -> Result<(), StoreError> {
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

pub(crate) fn read_meta(root: &Path) -> Result<Option<Meta>, StoreError> {
    let p = Paths::new(root).meta();
    if !p.exists() {
        return Ok(None);
    }
    Ok(Some(read_json(&p)?))
}

pub(crate) fn write_meta(root: &Path, meta: &Meta) -> Result<(), StoreError> {
    write_json(&Paths::new(root).meta(), meta)
}

pub(crate) fn write_passphrase_wrap(root: &Path, w: &PassphraseWrap) -> Result<(), StoreError> {
    write_json(&Paths::new(root).passphrase_wrap(), w)
}

pub(crate) fn read_passphrase_wrap(root: &Path) -> Result<PassphraseWrap, StoreError> {
    read_json(&Paths::new(root).passphrase_wrap())
}

pub(crate) fn write_device_blob(root: &Path, s: &SealedShareBlob) -> Result<(), StoreError> {
    write_json(&Paths::new(root).device_blob(), s)
}

pub(crate) fn read_device_blob(root: &Path) -> Result<SealedShareBlob, StoreError> {
    read_json(&Paths::new(root).device_blob())
}

pub(crate) fn write_yubi_blob(root: &Path, s: &crate::yubi::YubiShareBlob) -> Result<(), StoreError> {
    write_json(&Paths::new(root).yubi_blob(), s)
}

pub(crate) fn read_yubi_blob(root: &Path) -> Result<crate::yubi::YubiShareBlob, StoreError> {
    read_json(&Paths::new(root).yubi_blob())
}

pub(crate) fn yubi_blob_exists(root: &Path) -> bool {
    Paths::new(root).yubi_blob().exists()
}

pub(crate) fn read_pq_dk_wrap(root: &Path) -> Result<RootWrapped, StoreError> {
    read_json(&Paths::new(root).pq_dk_wrap())
}

pub(crate) fn write_bytes_atomic(path: &Path, data: &[u8]) -> Result<(), StoreError> {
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
        fs::rename(&tmp, path)?;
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

pub(crate) fn write_secret_envelope(root: &Path, name: &str, envelope: &[u8]) -> Result<(), StoreError> {
    sanitize_name(name)?;
    write_bytes_atomic(&Paths::new(root).secret_envelope(name), envelope)
}

pub(crate) fn read_secret_bytes(root: &Path, name: &str) -> Result<(Vec<u8>, bool), StoreError> {
    sanitize_name(name)?;
    let p = Paths::new(root);
    let envelope = p.secret_envelope(name);
    if envelope.exists() {
        return Ok((fs::read(envelope)?, true));
    }
    Ok((fs::read(p.secret(name))?, false))
}

pub(crate) fn read_canary_bytes(root: &Path) -> Result<(Vec<u8>, bool), StoreError> {
    let p = Paths::new(root);
    let envelope = p.canary_envelope();
    if envelope.exists() {
        return Ok((fs::read(envelope)?, true));
    }
    Ok((fs::read(p.canary())?, false))
}

/// Loop default / USB staging path under the vault root.
pub(crate) fn default_escrow_pending_path(root: &Path) -> PathBuf {
    root.join("escrow-PENDING-copy-to-usb.json")
}

/// True when two escrow paths name the same file after symlink-aware resolution.
pub(crate) fn same_escrow_path(left: &Path, right: &Path) -> Result<bool, StoreError> {
    Ok(resolve_escrow_path(left)? == resolve_escrow_path(right)?)
}

fn absolute_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(path),
            Err(_) => path.to_path_buf(),
        }
    }
}

fn pop_path_component(path: &Path) -> Option<(PathBuf, std::ffi::OsString)> {
    let mut comps: Vec<_> = path.components().collect();
    let last = comps.pop()?;
    if matches!(
        last,
        std::path::Component::RootDir | std::path::Component::Prefix(_)
    ) {
        return None;
    }
    let mut parent = PathBuf::new();
    for component in comps {
        parent.push(component.as_os_str());
    }
    Some((parent, last.as_os_str().to_os_string()))
}

fn push_lexical_component(out: &mut PathBuf, part: &std::ffi::OsStr) {
    if part == "." {
        return;
    }
    if part == ".." {
        match out.components().next_back() {
            Some(std::path::Component::Normal(_))
            | Some(std::path::Component::CurDir)
            | Some(std::path::Component::ParentDir) => {
                let _ = out.pop();
            }
            Some(std::path::Component::RootDir) | Some(std::path::Component::Prefix(_)) | None => {}
        }
        return;
    }
    out.push(part);
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        push_lexical_component(&mut out, component.as_os_str());
    }
    out
}

/// Resolve `path` by canonicalizing the longest existing ancestor, then
/// rejoining missing trailing components lexically. `ParentDir` never pops
/// `RootDir` or `Prefix`. An existing but unresolvable prefix (dangling
/// symlink, loop, or inaccessible entry) is an error and is not walked past.
fn resolve_escrow_path(path: &Path) -> Result<PathBuf, StoreError> {
    let abs = absolute_path(path);
    let mut current = abs.clone();
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match fs::canonicalize(&current) {
            Ok(canon) => {
                let mut out = canon;
                for part in missing.iter().rev() {
                    push_lexical_component(&mut out, part);
                }
                return Ok(out);
            }
            Err(err) => match fs::symlink_metadata(&current) {
                Ok(_) => {
                    return Err(StoreError::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!(
                            "escrow path prefix {} is unresolvable (dangling symlink, symlink loop, or non-directory/inaccessible prefix): {err}",
                            current.display()
                        ),
                    )));
                }
                Err(meta_err) if meta_err.kind() == std::io::ErrorKind::NotFound => {}
                Err(meta_err) => return Err(StoreError::Io(meta_err)),
            },
        }
        match pop_path_component(&current) {
            Some((parent, last)) => {
                missing.push(last);
                current = parent;
            }
            None => return Ok(lexical_normalize(&abs)),
        }
    }
}

/// Warning when the vault-root PENDING staging file is still on disk.
pub(crate) fn escrow_pending_warning(root: &Path, stale: bool) -> Option<String> {
    let pending = default_escrow_pending_path(root);
    if !pending.is_file() {
        return None;
    }
    if stale {
        Some(format!(
            "{} is stale and unusable after a re-split — do not move it offline; copy your current --escrow file to offline custody and remove this vault-root copy",
            pending.display()
        ))
    } else {
        Some(format!(
            "{} sits inside the vault root and co-locates the offline share with the device share under k=2; confirm it works with keeper recover (never move a stale copy offline after a re-split), copy your current --escrow file to offline custody, then remove the vault-root copy",
            pending.display()
        ))
    }
}

/// Record whether a leftover vault-root PENDING file is stale after this write.
pub(crate) fn sync_escrow_pending_stale_flag(
    root: &Path,
    escrow_path: &Path,
    meta: &mut Meta,
) -> Result<(), StoreError> {
    let pending = default_escrow_pending_path(root);
    if same_escrow_path(escrow_path, &pending)? {
        meta.escrow_pending_stale = None;
    } else if pending.is_file() {
        meta.escrow_pending_stale = Some(true);
    }
    Ok(())
}

/// Fail fast with a clear operator message before prompting for secrets.
pub(crate) fn require_escrow_exists(path: &Path) -> Result<(), StoreError> {
    if path.is_file() {
        Ok(())
    } else {
        Err(StoreError::Msg(format!(
            "escrow file not found: {}",
            path.display()
        )))
    }
}

pub(crate) fn write_escrow(path: &Path, s: &ShareJson) -> Result<(), StoreError> {
    write_json(path, s)
}

/// Write the offline share to the operator escrow path only.
///
/// A distinct `--escrow` path does not also write
/// `<vault-root>/escrow-PENDING-copy-to-usb.json`. Equivalent spellings of the
/// default staging path write that staging file once. Existing vault-root
/// PENDING files are left in place.
pub(crate) fn write_escrow_to_path(
    root: &Path,
    escrow_path: &Path,
    s: &ShareJson,
) -> Result<(), StoreError> {
    let pending = default_escrow_pending_path(root);
    if same_escrow_path(escrow_path, &pending)? {
        write_escrow(&pending, s)
    } else {
        write_escrow(escrow_path, s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_replaces_and_leaves_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("pq").join("blob");
        write_bytes_atomic(&p, b"one").unwrap();
        write_bytes_atomic(&p, b"two").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two");
        let leftovers: Vec<_> = fs::read_dir(dir.path().join("pq")).unwrap().flatten().collect();
        assert_eq!(leftovers.len(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
}
