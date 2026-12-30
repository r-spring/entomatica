//! Persistent registry, bundle installer, integrity verification, and per-add-on grants
//! stored strictly outside project repositories under `~/.entomatica/addons/`.

use super::codec;
use super::grants::{self, BoardScope, GrantRecord};
use super::manifest::{self, Capability, Manifest, Mode, Publisher, MANIFEST_MAX_BYTES};
use crate::home;
use crate::util::{fsx, path, time};
use anyhow::{bail, ensure, Context, Result};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_BUNDLE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_BUNDLE_FILES: usize = 4_096;
const MAX_PACKAGE_BYTES: usize = 65_536;
const RETENTIONS: [&str; 5] = ["volatile", "7d", "30d", "90d", "keep"];
const DEFAULT_RETENTION: &str = "30d";

static STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) version: String,
    #[serde(default)]
    pub(crate) description: String,
    pub(crate) mode: Mode,
    pub(crate) publisher: Publisher,
    pub(crate) unsigned: bool,
    pub(crate) manifest_digest: String,
    pub(crate) bundle_digest: String,
    #[serde(default)]
    pub(crate) has_bundle: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) linked_dir: Option<String>,
    pub(crate) state: String,
    pub(crate) enabled: bool,
    pub(crate) auto_start: bool,
    pub(crate) installed_at: u64,
    pub(crate) updated_at: u64,
    #[serde(default)]
    pub(crate) history: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct RegistryFile {
    schema: u8,
    addons: BTreeMap<String, Entry>,
}

impl Default for RegistryFile {
    fn default() -> Self {
        Self {
            schema: manifest::PROTOCOL,
            addons: BTreeMap::new(),
        }
    }
}

pub(crate) fn addons_dir() -> Result<PathBuf> {
    home::folder("addons")
}

fn registry_file() -> Result<PathBuf> {
    Ok(addons_dir()?.join("registry.json"))
}

fn grants_dir() -> Result<PathBuf> {
    let dir = addons_dir()?.join("grants");
    path::ensure_private_dir(&dir)?;
    Ok(dir)
}

fn grant_file(id: &str) -> Result<PathBuf> {
    ensure!(manifest::valid_id(id), "Invalid add-on ID");
    Ok(grants_dir()?.join(format!("{id}.json")))
}

fn installed_base() -> Result<PathBuf> {
    let dir = addons_dir()?.join("installed");
    path::ensure_private_dir(&dir)?;
    Ok(dir)
}

pub(crate) fn installed_root(entry: &Entry) -> Option<PathBuf> {
    if let Some(ref linked) = entry.linked_dir {
        let p = PathBuf::from(linked);
        if p.is_absolute() && !path::is_unc_path(&p) {
            return Some(p);
        }
        return None;
    }
    if !entry.has_bundle || !manifest::valid_id(&entry.id) || !manifest::valid_version(&entry.version) {
        return None;
    }
    installed_base().ok().map(|b| b.join(&entry.id).join(&entry.version))
}

pub(crate) fn grant_stamp(id: &str) -> Option<(Option<std::time::SystemTime>, Option<std::time::SystemTime>)> {
    let reg_mt = registry_file().ok().and_then(|p| fs::metadata(p).ok()).and_then(|m| m.modified().ok());
    let grant_mt = grant_file(id).ok().and_then(|p| fs::metadata(p).ok()).and_then(|m| m.modified().ok());
    Some((reg_mt, grant_mt))
}

pub(crate) fn auto_start_ids() -> Result<Vec<String>> {
    let reg = read_registry()?;
    Ok(reg
        .addons
        .values()
        .filter(|e| e.enabled && e.auto_start && e.mode != Mode::Companion)
        .map(|e| e.id.clone())
        .collect())
}

fn lock_registry() -> Result<File> {
    let lock_path = addons_dir()?.join("registry.lock");
    ensure!(
        !path::is_symlink_or_reparse(&lock_path),
        "Refusing to use symlinked registry lock"
    );
    let f = fsx::open_private_options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("opening {}", lock_path.display()))?;
    f.lock()?;
    Ok(f)
}

fn read_registry() -> Result<RegistryFile> {
    let f = registry_file()?;
    ensure!(!path::is_symlink_or_reparse(&f), "Refusing to read symlinked registry.json");
    let reg: RegistryFile = fsx::read_json_or_default(&f)?;
    if reg.addons.is_empty() && !f.exists() {
        return Ok(RegistryFile::default());
    }
    ensure!(reg.schema == manifest::PROTOCOL, "Unsupported add-on registry schema");
    Ok(reg)
}

fn write_registry(reg: &RegistryFile) -> Result<()> {
    let f = registry_file()?;
    ensure!(!path::is_symlink_or_reparse(&f), "Refusing to overwrite symlinked registry.json");
    fsx::write_json_atomic_private(&f, reg, true)
}

fn read_grant_opt(id: &str) -> Result<Option<GrantRecord>> {
    let f = grant_file(id)?;
    ensure!(!path::is_symlink_or_reparse(&f), "Refusing to read symlinked grant file");
    match fs::read_to_string(&f) {
        Ok(raw) => {
            let rec: GrantRecord = serde_json::from_str(crate::util::text::strip_bom(&raw))
                .with_context(|| format!("parsing grant record for {id}"))?;
            ensure!(rec.addon_id == id, "Grant record ID mismatch for {id}");
            Ok(Some(rec))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn write_grant(rec: &GrantRecord) -> Result<()> {
    let f = grant_file(&rec.addon_id)?;
    ensure!(!path::is_symlink_or_reparse(&f), "Refusing to overwrite symlinked grant file");
    fsx::write_json_atomic_private(&f, rec, true)
}

fn hex_lower(bytes: &[u8]) -> String {
    crate::util::hash::encode_lower_hex(bytes)
}

fn decode_hex_fixed<const N: usize>(s: &str) -> Result<[u8; N]> {
    let bytes = s.as_bytes();
    ensure!(bytes.len() == N * 2, "Invalid hex length");
    let mut out = [0u8; N];
    for (i, chunk) in bytes.as_chunks::<2>().0.iter().enumerate() {
        let hi = hex_nibble(chunk[0]).context("Invalid lowercase hex character")?;
        let lo = hex_nibble(chunk[1]).context("Invalid lowercase hex character")?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

fn sha256_file(p: &Path) -> Result<(String, u64)> {
    let mut f = fsx::open_private_options()
        .read(true)
        .open(p)
        .with_context(|| format!("opening {}", p.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65_536];
    let mut total = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        ensure!(total <= MAX_BUNDLE_BYTES, "Bundle exceeds 128 MiB limit");
        hasher.update(&buf[..n]);
    }
    Ok((hex_lower(&hasher.finalize()), total))
}

fn sha256_bytes_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_lower(&hasher.finalize())
}

fn collect_bundle_files(root: &Path) -> Result<BTreeMap<String, (PathBuf, String, u64)>> {
    ensure!(root.is_absolute(), "Add-on directory must be an absolute path");
    ensure!(!path::is_unc_path(root), "Add-on directory must be a local path");
    ensure!(
        !path::is_symlink_or_reparse(root),
        "Refusing to install from a symlink or reparse point"
    );
    let meta = fs::symlink_metadata(root).with_context(|| format!("inspecting {}", root.display()))?;
    ensure!(meta.is_dir(), "Add-on path must be a directory");

    let mut files: BTreeMap<String, (PathBuf, String, u64)> = BTreeMap::new();
    let mut stack: Vec<(PathBuf, String)> = vec![(root.to_path_buf(), String::new())];
    let mut total_bytes = 0u64;

    while let Some((dir, prefix)) = stack.pop() {
        let rd = fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))?;
        for item in rd {
            let entry = item?;
            let name_os = entry.file_name();
            let name = name_os
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("Bundle contains non-UTF-8 file name"))?;
            let full = entry.path();
            ensure!(
                !path::is_symlink_or_reparse(&full),
                "Refusing symlink or reparse point inside add-on bundle: {name}"
            );
            let rel = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}/{name}")
            };
            ensure!(
                manifest::valid_rel_path(&rel),
                "Unsafe or invalid relative path in add-on bundle: {rel}"
            );
            let ft = entry.file_type()?;
            if ft.is_dir() {
                stack.push((full, rel));
            } else if ft.is_file() {
                ensure!(
                    files.len() < MAX_BUNDLE_FILES,
                    "Add-on bundle exceeds maximum file count ({MAX_BUNDLE_FILES})"
                );
                let (digest, size) = sha256_file(&full)?;
                total_bytes = total_bytes.saturating_add(size);
                ensure!(total_bytes <= MAX_BUNDLE_BYTES, "Add-on bundle exceeds 128 MiB limit");
                files.insert(rel, (full, digest, size));
            } else {
                bail!("Add-on bundle contains unsupported non-file entry: {rel}");
            }
        }
    }
    Ok(files)
}

fn compute_bundle_digest(files: &BTreeMap<String, (PathBuf, String, u64)>) -> String {
    let mut hasher = Sha256::new();
    for (rel, (_, digest, _)) in files {
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(digest.as_bytes());
        hasher.update(b"\n");
    }
    hex_lower(&hasher.finalize())
}

fn verify_signature_if_present(
    manifest: &Manifest,
    manifest_digest: &str,
    bundle_digest: &str,
    files: &BTreeMap<String, (PathBuf, String, u64)>,
) -> Result<bool> {
    let pkg_entry = files.get("package.json");
    match (&manifest.publisher.ed25519, pkg_entry) {
        (Some(key_hex), Some((pkg_path, _, size))) => {
            ensure!(*size <= MAX_PACKAGE_BYTES as u64, "package.json exceeds 64 KiB");
            let pkg_bytes = fsx::read_capped(pkg_path, MAX_PACKAGE_BYTES)?;
            let pkg = codec::decode_object_no_dups(&pkg_bytes)
                .context("Invalid package.json signature envelope")?;
            verify_ed25519_envelope(manifest, manifest_digest, bundle_digest, key_hex, &pkg)?;
            Ok(false)
        }
        (Some(_), None) => {
            bail!("Manifest declares publisher.ed25519 key, but package.json signature envelope is missing");
        }
        (None, Some((pkg_path, _, size))) => {
            ensure!(*size <= MAX_PACKAGE_BYTES as u64, "package.json exceeds 64 KiB");
            let pkg_bytes = fsx::read_capped(pkg_path, MAX_PACKAGE_BYTES)?;
            let pkg = codec::decode_object_no_dups(&pkg_bytes)
                .context("Invalid package.json metadata")?;
            if let (Some(key_hex), Some(_)) = (
                pkg.get("ed25519").and_then(Value::as_str),
                pkg.get("sig").or_else(|| pkg.get("signature")).and_then(Value::as_str),
            ) {
                verify_ed25519_envelope(manifest, manifest_digest, bundle_digest, key_hex, &pkg)?;
                return Ok(false);
            }
            Ok(true)
        }
        (None, None) => Ok(true),
    }
}

fn verify_ed25519_envelope(
    manifest: &Manifest,
    manifest_digest: &str,
    bundle_digest: &str,
    key_hex: &str,
    pkg: &Value,
) -> Result<()> {
    let sig_hex = pkg
        .get("sig")
        .or_else(|| pkg.get("signature"))
        .and_then(Value::as_str)
        .context("package.json missing Ed25519 signature field")?;
    if let Some(m_dig) = pkg.get("manifest_digest").and_then(Value::as_str) {
        ensure!(m_dig == manifest_digest, "package.json manifest_digest does not match manifest.json");
    }
    if let Some(b_dig) = pkg.get("bundle_digest").and_then(Value::as_str) {
        ensure!(b_dig == bundle_digest, "package.json bundle_digest does not match bundle contents");
    }
    let key_bytes: [u8; 32] = decode_hex_fixed(key_hex).context("Invalid Ed25519 public key")?;
    let sig_bytes: [u8; 64] = decode_hex_fixed(sig_hex).context("Invalid Ed25519 signature")?;
    let vk = VerifyingKey::from_bytes(&key_bytes).context("Malformed Ed25519 public key")?;
    let sig = Signature::from_bytes(&sig_bytes);
    let message = format!(
        "entomatica-addon-v2\n{}\n{}\n{manifest_digest}\n{bundle_digest}\n",
        manifest.id, manifest.version
    );
    vk.verify_strict(message.as_bytes(), &sig)
        .context("Ed25519 signature verification failed")?;
    Ok(())
}

fn copy_bundle_atomic(
    id: &str,
    version: &str,
    files: &BTreeMap<String, (PathBuf, String, u64)>,
    #[cfg_attr(not(unix), allow(unused_variables))]
    unix_exec_rels: &BTreeSet<&str>,
) -> Result<()> {
    let id_dir = installed_base()?.join(id);
    path::ensure_private_dir(&id_dir)?;
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage = id_dir.join(format!(".stage-{version}-{}-{seq}", std::process::id()));
    let dest = id_dir.join(version);
    let old = id_dir.join(format!(".old-{version}-{}-{seq}", std::process::id()));

    path::ensure_private_dir(&stage)?;
    let copy_res = (|| -> Result<()> {
        for (rel, (src, expected_hash, expected_size)) in files {
            ensure!(
                !path::is_symlink_or_reparse(src),
                "Source file became a symlink during install: {rel}"
            );
            let target = stage.join(rel);
            if let Some(parent) = target.parent() {
                path::ensure_private_dir(parent)?;
            }
            let copied = fs::copy(src, &target)
                .with_context(|| format!("copying {rel}"))?;
            ensure!(copied == *expected_size, "Bundle file changed size during install: {rel}");
            let (actual_hash, _) = sha256_file(&target)?;
            ensure!(
                actual_hash == *expected_hash,
                "Bundle file changed contents during install: {rel}"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let base_mode = fs::symlink_metadata(src)
                    .map(|m| m.permissions().mode() & 0o700)
                    .unwrap_or(0o600);
                let mode = if unix_exec_rels.contains(rel.as_str()) {
                    base_mode | 0o700
                } else {
                    base_mode | 0o600
                };
                let _ = fs::set_permissions(&target, fs::Permissions::from_mode(mode));
            }
        }
        Ok(())
    })();

    if let Err(err) = copy_res {
        let _ = fs::remove_dir_all(&stage);
        return Err(err);
    }

    let had_dest = dest.exists();
    if had_dest {
        ensure!(
            !path::is_symlink_or_reparse(&dest),
            "Refusing to replace symlinked install directory"
        );
        if let Err(err) = fs::rename(&dest, &old) {
            let _ = fs::remove_dir_all(&stage);
            return Err(err).context("backing up previous installed version");
        }
    }

    if let Err(err) = fs::rename(&stage, &dest) {
        if had_dest {
            let _ = fs::rename(&old, &dest);
        }
        let _ = fs::remove_dir_all(&stage);
        return Err(err).context("activating staged add-on version");
    }

    if had_dest {
        let _ = fs::remove_dir_all(&old);
    }
    Ok(())
}

fn default_retention_for(manifest: &Manifest) -> String {
    manifest
        .storage
        .default_retention
        .clone()
        .filter(|r| RETENTIONS.contains(&r.as_str()))
        .unwrap_or_else(|| DEFAULT_RETENTION.to_owned())
}

pub(crate) fn install(dir: &Path) -> Result<Value> {
    let files = collect_bundle_files(dir)?;
    let (manifest_path, _, manifest_size) = files
        .get("manifest.json")
        .context("Add-on directory is missing manifest.json")?;
    ensure!(
        *manifest_size <= MANIFEST_MAX_BYTES as u64,
        "manifest.json exceeds 64 KiB"
    );
    let manifest_bytes = fsx::read_capped(manifest_path, MANIFEST_MAX_BYTES)?;
    let manifest = manifest::parse_manifest(&manifest_bytes)?;
    let manifest_digest = sha256_bytes_hex(&manifest_bytes);
    let bundle_digest = compute_bundle_digest(&files);

    for (target, rel) in &manifest.entry {
        ensure!(
            files.contains_key(rel),
            "Declared entry for {target} is missing from bundle: {rel}"
        );
    }
    for panel in &manifest.ui.panels {
        ensure!(
            files.contains_key(&panel.entry),
            "Declared UI panel entry '{}' is missing from bundle: {}",
            panel.id,
            panel.entry
        );
    }

    let unsigned = verify_signature_if_present(&manifest, &manifest_digest, &bundle_digest, &files)?;
    let unix_exec_rels: BTreeSet<&str> = manifest
        .entry
        .iter()
        .filter(|(target, _)| matches!(target.as_str(), "linux-x64" | "linux-arm64"))
        .map(|(_, rel)| rel.as_str())
        .collect();
    copy_bundle_atomic(&manifest.id, &manifest.version, &files, &unix_exec_rels)?;

    let _lock = lock_registry()?;
    let mut reg = read_registry()?;
    let now = time::now_u64();

    let (history, installed_at) = match reg.addons.get(&manifest.id) {
        Some(prev) => {
            let mut h = prev.history.clone();
            if prev.version != manifest.version && !h.contains(&prev.version) {
                h.push(prev.version.clone());
            }
            (h, prev.installed_at)
        }
        None => (Vec::new(), now),
    };

    // Preserve existing grants, enabled state, auto_start, board_scope, and retention when
    // upgrading without requiring re-approval (same publisher key, no newly required caps).
    let existing_grant = read_grant_opt(&manifest.id)?;
    let next_epoch = existing_grant
        .as_ref()
        .map_or(1, |g| g.grant_epoch.saturating_add(1));
    let keep_prev = existing_grant
        .as_ref()
        .is_some_and(|prev| !grants::requires_reapproval(prev, &manifest, &prev.granted));

    let (enabled, auto_start, granted, board_scope, retention) = if keep_prev {
        let prev = existing_grant.as_ref().unwrap();
        let ret = if RETENTIONS.contains(&prev.retention.as_str())
            && (manifest.storage.retention_options.is_empty()
                || manifest.storage.retention_options.contains(&prev.retention))
        {
            prev.retention.clone()
        } else {
            default_retention_for(&manifest)
        };
        (
            prev.enabled,
            prev.auto_start,
            prev.granted.clone(),
            prev.board_scope.clone(),
            ret,
        )
    } else {
        (
            false,
            false,
            Vec::new(),
            BoardScope::Specific(Vec::new()),
            default_retention_for(&manifest),
        )
    };

    let state = if enabled { "enabled" } else { "installed" }.to_owned();
    let entry = Entry {
        id: manifest.id.clone(),
        name: manifest.name.clone(),
        version: manifest.version.clone(),
        description: manifest.description.clone(),
        mode: manifest.mode,
        publisher: manifest.publisher.clone(),
        unsigned,
        manifest_digest: manifest_digest.clone(),
        bundle_digest: bundle_digest.clone(),
        has_bundle: true,
        linked_dir: None,
        state: state.clone(),
        enabled,
        auto_start,
        installed_at,
        updated_at: now,
        history,
    };

    let grant = GrantRecord {
        addon_id: manifest.id.clone(),
        manifest_digest: manifest_digest.clone(),
        publisher_key: manifest.publisher.ed25519.clone(),
        grant_epoch: next_epoch,
        enabled,
        auto_start,
        granted,
        board_scope,
        retention: retention.clone(),
    };

    write_grant(&grant)?;
    reg.addons.insert(manifest.id.clone(), entry);
    write_registry(&reg)?;

    Ok(json!({
        "id": manifest.id,
        "name": manifest.name,
        "version": manifest.version,
        "description": manifest.description,
        "mode": manifest.mode,
        "publisher": manifest.publisher,
        "unsigned": unsigned,
        "linked": false,
        "manifest_digest": manifest_digest,
        "bundle_digest": bundle_digest,
        "requires": manifest.requires,
        "optional": manifest.optional,
        "ui": manifest.ui,
        "storage": manifest.storage,
        "retention": retention,
        "state": state,
        "enabled": enabled,
        "auto_start": auto_start,
        "grant_epoch": next_epoch
    }))
}

/// Registers a local development add-on directory by path without copying its bundle.
/// Manifests are re-validated cleanly on every load so edits take effect without reinstalling.
pub(crate) fn link(dir: &Path) -> Result<Value> {
    let raw_canon = fs::canonicalize(dir)
        .with_context(|| format!("resolving add-on directory {}", dir.display()))?;
    ensure!(!path::is_unc_path(&raw_canon), "Add-on directory must be a local path");
    let canon = path::plain_path(&raw_canon);
    ensure!(canon.is_dir(), "Add-on path must be a directory");

    let manifest_path = canon.join("manifest.json");
    ensure!(
        manifest_path.is_file(),
        "Add-on directory is missing manifest.json"
    );
    ensure!(
        !path::is_symlink_or_reparse(&manifest_path),
        "Refusing to read symlinked manifest.json"
    );
    let manifest_bytes = fsx::read_capped(&manifest_path, MANIFEST_MAX_BYTES)?;
    let manifest = manifest::parse_manifest(&manifest_bytes)?;
    let manifest_digest = sha256_bytes_hex(&manifest_bytes);

    for (target, rel) in &manifest.entry {
        let p = canon.join(rel);
        ensure!(
            path::path_inside(&p, &canon) && p.is_file(),
            "Declared entry for {target} is missing from directory: {rel}"
        );
    }
    for panel in &manifest.ui.panels {
        let p = canon.join(&panel.entry);
        ensure!(
            path::path_inside(&p, &canon) && p.is_file(),
            "Declared UI panel entry '{}' is missing from directory: {}",
            panel.id,
            panel.entry
        );
    }

    let _lock = lock_registry()?;
    let mut reg = read_registry()?;
    let now = time::now_u64();
    let (history, installed_at) = match reg.addons.get(&manifest.id) {
        Some(prev) => {
            let mut h = prev.history.clone();
            if prev.version != manifest.version && !h.contains(&prev.version) {
                h.push(prev.version.clone());
            }
            (h, prev.installed_at)
        }
        None => (Vec::new(), now),
    };

    let existing_grant = read_grant_opt(&manifest.id)?;
    let next_epoch = existing_grant
        .as_ref()
        .map_or(1, |g| g.grant_epoch.saturating_add(1));
    let keep_prev = existing_grant
        .as_ref()
        .is_some_and(|prev| !grants::requires_reapproval(prev, &manifest, &prev.granted));

    let (enabled, auto_start, granted, board_scope, retention) = if keep_prev {
        let prev = existing_grant.as_ref().unwrap();
        let ret = if RETENTIONS.contains(&prev.retention.as_str())
            && (manifest.storage.retention_options.is_empty()
                || manifest.storage.retention_options.contains(&prev.retention))
        {
            prev.retention.clone()
        } else {
            default_retention_for(&manifest)
        };
        (
            prev.enabled,
            prev.auto_start,
            prev.granted.clone(),
            prev.board_scope.clone(),
            ret,
        )
    } else {
        (
            false,
            false,
            Vec::new(),
            BoardScope::Specific(Vec::new()),
            default_retention_for(&manifest),
        )
    };

    let state = if enabled { "enabled" } else { "installed" }.to_owned();
    let canon_str = canon.to_string_lossy().into_owned();
    let entry = Entry {
        id: manifest.id.clone(),
        name: manifest.name.clone(),
        version: manifest.version.clone(),
        description: manifest.description.clone(),
        mode: manifest.mode,
        publisher: manifest.publisher.clone(),
        unsigned: true,
        manifest_digest: manifest_digest.clone(),
        bundle_digest: manifest_digest.clone(),
        has_bundle: false,
        linked_dir: Some(canon_str.clone()),
        state: state.clone(),
        enabled,
        auto_start,
        installed_at,
        updated_at: now,
        history,
    };

    let grant = GrantRecord {
        addon_id: manifest.id.clone(),
        manifest_digest: manifest_digest.clone(),
        publisher_key: manifest.publisher.ed25519.clone(),
        grant_epoch: next_epoch,
        enabled,
        auto_start,
        granted,
        board_scope,
        retention: retention.clone(),
    };

    write_grant(&grant)?;
    reg.addons.insert(manifest.id.clone(), entry);
    write_registry(&reg)?;

    Ok(json!({
        "id": manifest.id,
        "name": manifest.name,
        "version": manifest.version,
        "description": manifest.description,
        "mode": manifest.mode,
        "publisher": manifest.publisher,
        "unsigned": true,
        "linked": true,
        "install_dir": canon_str,
        "manifest_digest": manifest_digest,
        "requires": manifest.requires,
        "optional": manifest.optional,
        "ui": manifest.ui,
        "storage": manifest.storage,
        "retention": retention,
        "state": state,
        "enabled": enabled,
        "auto_start": auto_start,
        "grant_epoch": next_epoch
    }))
}

pub(crate) fn load_installed(id: &str) -> Result<(Entry, Manifest, GrantRecord)> {
    ensure!(manifest::valid_id(id), "Invalid add-on ID");
    let reg = read_registry()?;
    let entry = reg
        .addons
        .get(id)
        .cloned()
        .with_context(|| format!("Add-on {id} is not installed"))?;
    let root = installed_root(&entry)
        .with_context(|| format!("Add-on {id} has no installed bundle directory"))?;
    let m_path = root.join("manifest.json");
    ensure!(
        !path::is_symlink_or_reparse(&m_path),
        "Refusing to read symlinked installed manifest"
    );
    let m_bytes = fsx::read_capped(&m_path, MANIFEST_MAX_BYTES)?;
    if entry.linked_dir.is_none() {
        let actual_digest = sha256_bytes_hex(&m_bytes);
        ensure!(
            actual_digest == entry.manifest_digest,
            "Installed manifest digest mismatch for {id}"
        );
    }
    let m = manifest::parse_manifest(&m_bytes)?;
    ensure!(m.id == entry.id, "Manifest ID mismatch for linked add-on {id}");
    let grant = read_grant_opt(id)?.unwrap_or_else(|| GrantRecord {
        addon_id: id.to_owned(),
        manifest_digest: entry.manifest_digest.clone(),
        publisher_key: entry.publisher.ed25519.clone(),
        grant_epoch: 0,
        enabled: false,
        auto_start: false,
        granted: Vec::new(),
        board_scope: BoardScope::Specific(Vec::new()),
        retention: default_retention_for(&m),
    });
    Ok((entry, m, grant))
}

pub(crate) fn enable(
    id: &str,
    caps: &[String],
    all_boards: bool,
    board_id: Option<&str>,
    auto_start: bool,
    retention: Option<&str>,
) -> Result<Value> {
    let _lock = lock_registry()?;
    let mut reg = read_registry()?;
    let entry = reg
        .addons
        .get_mut(id)
        .with_context(|| format!("Add-on {id} is not installed"))?;
    let root = installed_root(entry)
        .with_context(|| format!("Add-on {id} has no installed bundle directory"))?;
    let m_bytes = fsx::read_capped(&root.join("manifest.json"), MANIFEST_MAX_BYTES)?;
    let actual_digest = sha256_bytes_hex(&m_bytes);
    if entry.linked_dir.is_none() {
        ensure!(
            actual_digest == entry.manifest_digest,
            "Installed manifest digest mismatch for {id}"
        );
    } else {
        entry.manifest_digest = actual_digest;
    }
    let m = manifest::parse_manifest(&m_bytes)?;
    ensure!(m.id == entry.id, "Manifest ID mismatch for add-on {id}");
    if entry.linked_dir.is_some() {
        entry.name = m.name.clone();
        entry.version = m.version.clone();
        entry.description = m.description.clone();
        entry.mode = m.mode;
    }

    let declared: BTreeSet<Capability> = m.requires.iter().chain(&m.optional).copied().collect();
    let mut granted: Vec<Capability> = Vec::new();
    let mut seen: BTreeSet<Capability> = BTreeSet::new();
    for raw in caps {
        let cap = Capability::parse(raw)
            .with_context(|| format!("Unknown capability: {raw}"))?;
        ensure!(
            declared.contains(&cap),
            "Capability '{}' is not declared by add-on {id}",
            cap.as_str()
        );
        if seen.insert(cap) {
            granted.push(cap);
        }
    }

    let missing: Vec<&str> = m
        .requires
        .iter()
        .filter(|c| !seen.contains(c))
        .map(|c| c.as_str())
        .collect();
    ensure!(
        missing.is_empty(),
        "Add-on {id} requires capabilities not granted: {}",
        missing.join(", ")
    );

    let existing = read_grant_opt(id)?;
    let board_scope = if all_boards {
        ensure!(
            seen.contains(&Capability::BoardMulti),
            "Granting all boards requires the board.multi capability"
        );
        BoardScope::All
    } else if let Some(bid) = board_id {
        let trusted = home::list_trusted_boards()?;
        ensure!(
            trusted.iter().any(|(b, _)| b == bid),
            "Board {bid} is not trusted on this computer"
        );
        BoardScope::Specific(vec![bid.to_owned()])
    } else if let Some(prev) = &existing {
        match &prev.board_scope {
            BoardScope::All => BoardScope::All,
            BoardScope::Specific(list) if !list.is_empty() => BoardScope::Specific(list.clone()),
            BoardScope::Specific(_) => BoardScope::All,
        }
    } else {
        BoardScope::All
    };

    let chosen_retention = match retention {
        Some(r) => {
            ensure!(
                RETENTIONS.contains(&r),
                "Retention must be one of: {}",
                RETENTIONS.join(", ")
            );
            if !m.storage.retention_options.is_empty() {
                ensure!(
                    m.storage.retention_options.iter().any(|o| o == r),
                    "Retention '{r}' is not offered by add-on {id}"
                );
            }
            r.to_owned()
        }
        None => existing
            .as_ref()
            .map(|g| g.retention.clone())
            .filter(|r| RETENTIONS.contains(&r.as_str()))
            .unwrap_or_else(|| default_retention_for(&m)),
    };

    let next_epoch = existing
        .as_ref()
        .map_or(1, |g| g.grant_epoch.saturating_add(1));

    let grant = GrantRecord {
        addon_id: id.to_owned(),
        manifest_digest: entry.manifest_digest.clone(),
        publisher_key: m.publisher.ed25519.clone(),
        grant_epoch: next_epoch,
        enabled: true,
        auto_start,
        granted: granted.clone(),
        board_scope: board_scope.clone(),
        retention: chosen_retention.clone(),
    };

    write_grant(&grant)?;
    entry.enabled = true;
    entry.auto_start = auto_start;
    entry.state = "enabled".to_owned();
    entry.updated_at = time::now_u64();
    write_registry(&reg)?;

    Ok(json!({
        "id": id,
        "enabled": true,
        "auto_start": auto_start,
        "state": "enabled",
        "grant_epoch": next_epoch,
        "granted": granted,
        "board_scope": board_scope,
        "retention": chosen_retention
    }))
}

pub(crate) fn disable(id: &str) -> Result<Value> {
    ensure!(manifest::valid_id(id), "Invalid add-on ID");
    let _lock = lock_registry()?;
    let mut reg = read_registry()?;
    let entry = reg
        .addons
        .get_mut(id)
        .with_context(|| format!("Add-on {id} is not installed"))?;
    let mut grant = read_grant_opt(id)?.unwrap_or_else(|| GrantRecord {
        addon_id: id.to_owned(),
        manifest_digest: entry.manifest_digest.clone(),
        publisher_key: entry.publisher.ed25519.clone(),
        grant_epoch: 0,
        enabled: false,
        auto_start: false,
        granted: Vec::new(),
        board_scope: BoardScope::Specific(Vec::new()),
        retention: DEFAULT_RETENTION.to_owned(),
    });
    grant.grant_epoch = grant.grant_epoch.saturating_add(1);
    grant.enabled = false;
    write_grant(&grant)?;

    entry.enabled = false;
    entry.state = "disabled".to_owned();
    entry.updated_at = time::now_u64();
    write_registry(&reg)?;

    Ok(json!({
        "id": id,
        "enabled": false,
        "state": "disabled",
        "grant_epoch": grant.grant_epoch
    }))
}

pub(crate) fn revoke(id: &str) -> Result<Value> {
    ensure!(manifest::valid_id(id), "Invalid add-on ID");
    let _lock = lock_registry()?;
    let mut reg = read_registry()?;
    let entry = reg
        .addons
        .get_mut(id)
        .with_context(|| format!("Add-on {id} is not installed"))?;
    let next_epoch = read_grant_opt(id)?
        .map_or(1, |g| g.grant_epoch.saturating_add(1));
    let grant = GrantRecord {
        addon_id: id.to_owned(),
        manifest_digest: entry.manifest_digest.clone(),
        publisher_key: entry.publisher.ed25519.clone(),
        grant_epoch: next_epoch,
        enabled: false,
        auto_start: false,
        granted: Vec::new(),
        board_scope: BoardScope::Specific(Vec::new()),
        retention: DEFAULT_RETENTION.to_owned(),
    };
    write_grant(&grant)?;

    entry.enabled = false;
    entry.auto_start = false;
    entry.state = "revoked".to_owned();
    entry.updated_at = time::now_u64();
    write_registry(&reg)?;

    Ok(json!({
        "id": id,
        "enabled": false,
        "state": "revoked",
        "grant_epoch": next_epoch
    }))
}

pub(crate) fn purge_data(id: &str) -> Result<Value> {
    ensure!(manifest::valid_id(id), "Invalid add-on ID");
    let _ = super::supervisor::remove_runtime_logs(id);
    let data_base = addons_dir()?.join("data");
    let target = data_base.join(id);
    if !target.exists() && fs::symlink_metadata(&target).is_err() {
        return Ok(json!({ "id": id, "purged": false }));
    }
    ensure!(
        !path::is_symlink_or_reparse(&target),
        "Refusing to purge symlinked add-on data directory"
    );
    ensure!(
        path::path_inside(&target, &data_base),
        "Add-on data directory escapes addons/data root"
    );
    fs::remove_dir_all(&target)
        .with_context(|| format!("removing add-on data directory for {id}"))?;
    Ok(json!({ "id": id, "purged": true }))
}

pub(crate) fn uninstall(id: &str, delete_data: bool) -> Result<Value> {
    ensure!(manifest::valid_id(id), "Invalid add-on ID");
    let _lock = lock_registry()?;
    let mut reg = read_registry()?;
    let existed = reg.addons.remove(id).is_some();
    ensure!(existed, "Add-on {id} is not installed");
    write_registry(&reg)?;

    let install_dir = installed_base()?.join(id);
    if install_dir.exists() || fs::symlink_metadata(&install_dir).is_ok() {
        ensure!(
            !path::is_symlink_or_reparse(&install_dir),
            "Refusing to remove symlinked install directory"
        );
        let _ = fs::remove_dir_all(&install_dir);
    }
    let gf = grant_file(id)?;
    let _ = fsx::remove_if_exists(&gf);
    let _ = super::supervisor::remove_runtime_state(id);

    let purged = if delete_data {
        purge_data(id)?["purged"].as_bool().unwrap_or(false)
    } else {
        false
    };
    Ok(json!({
        "id": id,
        "uninstalled": true,
        "data_purged": purged
    }))
}

pub(crate) fn list() -> Result<Value> {
    let reg = read_registry()?;
    let live_statuses = super::supervisor::live_status_map();
    let mut items = Vec::with_capacity(reg.addons.len());
    for entry in reg.addons.values() {
        let grant = read_grant_opt(&entry.id).ok().flatten();
        let root = installed_root(entry);
        let manifest = root
            .as_ref()
            .and_then(|r| fsx::read_capped(&r.join("manifest.json"), MANIFEST_MAX_BYTES).ok())
            .and_then(|b| manifest::parse_manifest(&b).ok());
        let install_dir = root.map(|p| p.to_string_lossy().into_owned());
        let live = live_statuses.get(&entry.id);
        let runtime_state = live
            .and_then(|v| v.get("state").and_then(Value::as_str))
            .unwrap_or(entry.state.as_str());
        items.push(json!({
            "id": entry.id,
            "name": manifest.as_ref().map_or(entry.name.as_str(), |m| m.name.as_str()),
            "version": manifest.as_ref().map_or(entry.version.as_str(), |m| m.version.as_str()),
            "description": manifest.as_ref().map_or(entry.description.as_str(), |m| m.description.as_str()),
            "mode": manifest.as_ref().map_or(entry.mode, |m| m.mode),
            "publisher": entry.publisher,
            "unsigned": entry.unsigned,
            "linked": entry.linked_dir.is_some(),
            "manifest_digest": entry.manifest_digest,
            "state": runtime_state,
            "running": live.and_then(|v| v.get("running").and_then(Value::as_bool)).unwrap_or(false),
            "pid": live.and_then(|v| v.get("pid").cloned()).unwrap_or(Value::Null),
            "started_at": live.and_then(|v| v.get("started_at").cloned()).unwrap_or(Value::Null),
            "last_error": live.and_then(|v| v.get("last_error").cloned()).unwrap_or(Value::Null),
            "stderr_lines": live.and_then(|v| v.get("stderr_lines").and_then(Value::as_u64)).unwrap_or(0),
            "web_url": live.and_then(|v| v.get("web_url").cloned()).unwrap_or(Value::Null),
            "connected": live.and_then(|v| v.get("connected").and_then(Value::as_bool)).unwrap_or(false),
            "lag": live.and_then(|v| v.get("lag").and_then(Value::as_u64)).unwrap_or(0),
            "accepted": live.and_then(|v| v.get("accepted").and_then(Value::as_u64)).unwrap_or(0),
            "dropped": live.and_then(|v| v.get("dropped").and_then(Value::as_u64)).unwrap_or(0),
            "restarts": live.and_then(|v| v.get("restarts").and_then(Value::as_u64)).unwrap_or(0),
            "enabled": entry.enabled,
            "auto_start": entry.auto_start,
            "requires": manifest.as_ref().map(|m| &m.requires).cloned().unwrap_or_default(),
            "optional": manifest.as_ref().map(|m| &m.optional).cloned().unwrap_or_default(),
            "grant_epoch": grant.as_ref().map_or(0, |g| g.grant_epoch),
            "granted": grant.as_ref().map(|g| &g.granted),
            "board_scope": grant.as_ref().map(|g| &g.board_scope),
            "retention": grant.as_ref().map(|g| g.retention.as_str()),
            "panels": manifest.as_ref().map(|m| &m.ui.panels).cloned().unwrap_or_default(),
            "slots": manifest.as_ref().map(|m| &m.ui.slots).cloned().unwrap_or_default(),
            "install_dir": install_dir,
            "installed_at": entry.installed_at,
            "updated_at": entry.updated_at
        }));
    }
    Ok(json!({ "v": manifest::PROTOCOL, "addons": items }))
}

pub(crate) fn grants(id: Option<&str>) -> Result<Value> {
    if let Some(addon_id) = id {
        ensure!(manifest::valid_id(addon_id), "Invalid add-on ID");
        let rec = read_grant_opt(addon_id)?
            .with_context(|| format!("No grant record for add-on {addon_id}"))?;
        return Ok(serde_json::to_value(rec)?);
    }
    let reg = read_registry()?;
    let mut all = Vec::with_capacity(reg.addons.len());
    for addon_id in reg.addons.keys() {
        if let Some(rec) = read_grant_opt(addon_id)? {
            all.push(rec);
        }
    }
    Ok(json!({ "v": manifest::PROTOCOL, "grants": all }))
}

pub(crate) fn entry_ids() -> Result<Vec<String>> {
    Ok(read_registry()?.addons.keys().cloned().collect())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct RestoreHome(Option<std::ffi::OsString>);
    impl Drop for RestoreHome {
        fn drop(&mut self) {
            match self.0.take() {
                Some(v) => std::env::set_var("ENTOMATICA_HOME", v),
                None => std::env::remove_var("ENTOMATICA_HOME"),
            }
        }
    }

    #[test]
    fn copy_bundle_atomic_marks_linux_entry_executable() -> Result<()> {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = RestoreHome(std::env::var_os("ENTOMATICA_HOME"));
        let tmp = tempfile::tempdir()?;
        let home = tmp.path().canonicalize()?;
        let src_dir = tmp.path().join("src");
        fs::create_dir_all(src_dir.join("bin/linux-x64"))?;
        let bin = src_dir.join("bin/linux-x64/demo");
        fs::write(&bin, b"#!/bin/sh\n")?;
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o644))?;
        std::env::set_var("ENTOMATICA_HOME", &home);

        let files = collect_bundle_files(&src_dir)?;
        let mut exec_rels = BTreeSet::new();
        exec_rels.insert("bin/linux-x64/demo");
        copy_bundle_atomic("example.exec-test", "0.1.0", &files, &exec_rels)?;

        let installed_bin = installed_base()?
            .join("example.exec-test/0.1.0/bin/linux-x64/demo");
        let mode = fs::symlink_metadata(&installed_bin)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        Ok(())
    }

    #[test]
    fn copy_bundle_atomic_preserves_exec_on_readonly_helpers() -> Result<()> {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = RestoreHome(std::env::var_os("ENTOMATICA_HOME"));
        let tmp = tempfile::tempdir()?;
        let home = tmp.path().canonicalize()?;
        let src_dir = tmp.path().join("src");
        fs::create_dir_all(src_dir.join("helpers"))?;
        let ro_helper = src_dir.join("helpers/tool.sh");
        fs::write(&ro_helper, b"#!/bin/sh\necho ok\n")?;
        fs::set_permissions(&ro_helper, fs::Permissions::from_mode(0o555))?;
        let ro_data = src_dir.join("helpers/readme.txt");
        fs::write(&ro_data, b"hello\n")?;
        fs::set_permissions(&ro_data, fs::Permissions::from_mode(0o444))?;
        std::env::set_var("ENTOMATICA_HOME", &home);

        let files = collect_bundle_files(&src_dir)?;
        let exec_rels = BTreeSet::new();
        copy_bundle_atomic("example.helper-exec", "0.1.0", &files, &exec_rels)?;

        let installed_helper = installed_base()?
            .join("example.helper-exec/0.1.0/helpers/tool.sh");
        let helper_mode = fs::symlink_metadata(&installed_helper)?.permissions().mode() & 0o777;
        assert_eq!(helper_mode, 0o700);

        let installed_data = installed_base()?
            .join("example.helper-exec/0.1.0/helpers/readme.txt");
        let data_mode = fs::symlink_metadata(&installed_data)?.permissions().mode() & 0o777;
        assert_eq!(data_mode, 0o600);
        Ok(())
    }

    #[test]
    fn uninstall_removes_runtime_json_and_list_exposes_panel_metadata() -> Result<()> {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = RestoreHome(std::env::var_os("ENTOMATICA_HOME"));
        let tmp = tempfile::tempdir()?;
        let home = tmp.path().canonicalize()?;
        std::env::set_var("ENTOMATICA_HOME", &home);

        let bundle = tmp.path().join("bundle");
        fs::create_dir_all(bundle.join("ui"))?;
        fs::write(bundle.join("ui/panel.html"), b"<html></html>")?;
        fs::write(
            bundle.join("manifest.json"),
            serde_json::to_vec_pretty(&json!({
                "schema": 2,
                "id": "example.panel-meta",
                "name": "Panel Meta",
                "version": "0.1.0",
                "description": "Metadata contract test",
                "publisher": { "name": "Test", "ed25519": null },
                "mode": "companion",
                "requires": ["telemetry.lifecycle", "ui.panel"],
                "optional": ["ui.slots"],
                "ui": {
                    "panels": [{ "id": "main", "title": "Main Panel", "entry": "ui/panel.html", "placement": "tab" }],
                    "slots": [{ "id": "pill", "mount": "bar.pill" }]
                },
                "storage": { "requested": false, "retention_options": ["volatile"], "default_retention": "volatile" }
            }))?,
        )?;
        install(&bundle)?;

        let listed = list()?;
        let item = listed["addons"]
            .as_array()
            .and_then(|a| a.iter().find(|x| x["id"] == "example.panel-meta"))
            .expect("addon in list");
        assert_eq!(item["requires"], json!(["telemetry.lifecycle", "ui.panel"]));
        assert_eq!(item["optional"], json!(["ui.slots"]));
        assert_eq!(item["panels"][0]["entry"], "ui/panel.html");
        assert_eq!(item["slots"][0]["id"], "pill");
        assert!(item["install_dir"].as_str().is_some_and(|p| p.contains("example.panel-meta")));

        // Touch runtime state via status, then uninstall and assert runtime/<id>.json is gone.
        let status_val = super::super::supervisor::status(Some("example.panel-meta"))?;
        assert_eq!(status_val["requires"], json!(["telemetry.lifecycle", "ui.panel"]));
        assert_eq!(status_val["panels"][0]["entry"], "ui/panel.html");
        assert_eq!(status_val["install_dir"], item["install_dir"]);

        let rt_dir = addons_dir()?.join("runtime");
        fs::create_dir_all(&rt_dir)?;
        let rt_json = rt_dir.join("example.panel-meta.json");
        fs::write(&rt_json, b"{}")?;
        assert!(rt_json.exists());

        uninstall("example.panel-meta", false)?;
        assert!(!rt_json.exists());
        Ok(())
    }

    #[test]
    fn upgrade_preserves_grants_when_no_reapproval_and_link_registers_dev_dir() -> Result<()> {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = RestoreHome(std::env::var_os("ENTOMATICA_HOME"));
        let tmp = tempfile::tempdir()?;
        let home = tmp.path().canonicalize()?;
        std::env::set_var("ENTOMATICA_HOME", &home);

        let bundle = tmp.path().join("bundle");
        fs::create_dir_all(&bundle)?;
        let mk_manifest = |ver: &str, req: Value| {
            serde_json::to_vec_pretty(&json!({
                "schema": 2,
                "id": "example.upgrade-test",
                "name": "Upgrade Test",
                "version": ver,
                "description": "Upgrade preservation test",
                "publisher": { "name": "Test", "ed25519": null },
                "mode": "companion",
                "requires": req,
                "optional": ["board.multi"],
                "storage": { "requested": true, "retention_options": ["volatile", "30d"], "default_retention": "30d" }
            }))
            .unwrap()
        };

        fs::write(bundle.join("manifest.json"), mk_manifest("1.0.0", json!(["telemetry.lifecycle"])))?;
        install(&bundle)?;
        let enabled = enable(
            "example.upgrade-test",
            &["telemetry.lifecycle".into(), "board.multi".into()],
            false,
            None,
            true,
            Some("30d"),
        )?;
        assert_eq!(enabled["enabled"], true);
        assert_eq!(enabled["auto_start"], true);
        assert_eq!(enabled["board_scope"]["kind"], "all");

        // Patch upgrade with identical caps must preserve enabled, auto_start, board_scope, and retention.
        fs::write(bundle.join("manifest.json"), mk_manifest("1.0.1", json!(["telemetry.lifecycle"])))?;
        let upgraded = install(&bundle)?;
        assert_eq!(upgraded["enabled"], true);
        assert_eq!(upgraded["auto_start"], true);
        assert_eq!(upgraded["state"], "enabled");
        let (_, _, g) = load_installed("example.upgrade-test")?;
        assert!(g.enabled);
        assert!(g.auto_start);
        assert_eq!(g.board_scope, BoardScope::All);
        assert_eq!(g.retention, "30d");

        // Upgrade requesting a NEW required capability must fail-closed and require re-approval.
        fs::write(
            bundle.join("manifest.json"),
            mk_manifest("2.0.0", json!(["telemetry.lifecycle", "board.tasks"])),
        )?;
        let major = install(&bundle)?;
        assert_eq!(major["enabled"], false);
        assert_eq!(major["auto_start"], false);
        assert_eq!(major["state"], "installed");

        // Link dev directory without copying bundle, editing manifest live without digest errors.
        let dev_dir = tmp.path().join("dev-addon");
        fs::create_dir_all(dev_dir.join("ui"))?;
        fs::write(dev_dir.join("ui/index.html"), "<html></html>")?;
        fs::write(dev_dir.join("addon.js"), "console.log('ok');\n")?;
        fs::write(
            dev_dir.join("manifest.json"),
            serde_json::to_vec_pretty(&json!({
                "schema": 2,
                "id": "example.linked-dev",
                "name": "Linked Dev",
                "version": "0.1.0",
                "description": "Linked test",
                "publisher": { "name": "Test", "ed25519": null },
                "mode": "hybrid",
                "entry": { "node": "addon.js" },
                "requires": ["board.tasks", "ui.panel"],
                "optional": [],
                "ui": {
                    "panels": [{ "id": "main", "title": "Main", "entry": "ui/index.html", "default_placement": "floating", "placements": ["floating", "tab"] }]
                },
                "storage": { "requested": false, "retention_options": ["volatile"], "default_retention": "volatile" }
            }))?,
        )?;
        let linked = link(&dev_dir)?;
        assert_eq!(linked["linked"], true);
        let (_, m1, _) = load_installed("example.linked-dev")?;
        assert_eq!(m1.version, "0.1.0");

        // Live edit manifest version on disk -> load_installed re-reads cleanly!
        let edited = fs::read_to_string(dev_dir.join("manifest.json"))?.replace("0.1.0", "0.1.1");
        fs::write(dev_dir.join("manifest.json"), edited)?;
        let (_, m2, _) = load_installed("example.linked-dev")?;
        assert_eq!(m2.version, "0.1.1");
        Ok(())
    }
}
