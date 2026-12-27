//! Verify a user-selected package. Only the signed, checked bytes leave this module.

use super::{inspect, Manifest, MAX_BYTES};
use crate::util::path::{is_windows_reserved_name, path_inside};
use anyhow::{ensure, Context, Result};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

// Hard limits. A package over either limit is rejected in full.
const MAX_FILES: usize = 128;
const MAX_PAYLOAD: u64 = 64 * 1024 * 1024;
const DOMAIN: &[u8] = b"entomatica-package-v1\n";

#[must_use]
pub(super) struct Verified {
    pub(super) manifest: Manifest,
    pub(super) digest: String,
    pub(super) publisher: String,
    pub(super) image: Vec<u8>,
    pub(super) platform: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    inventory: Inventory,
    signature: String,
}

// Declaration and array order are part of the canonical signature format.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Inventory {
    manifest_sha256: String,
    publisher: String,
    platform: String,
    entry: String,
    files: Vec<Payload>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    name: String,
    bytes: u64,
    sha256: String,
}

fn signed_bytes(inventory: &Inventory) -> Result<Vec<u8>> {
    let mut bytes = DOMAIN.to_vec();
    serde_json::to_writer(&mut bytes, inventory)?;
    Ok(bytes)
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn hex<const N: usize>(value: &str) -> Result<[u8; N]> {
    ensure!(
        value.len() == N * 2
            && value
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
        "Expected lowercase hex"
    );
    let mut bytes = [0; N];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[2 * i..2 * i + 2], 16)?;
    }
    Ok(bytes)
}

fn platform() -> Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Ok("linux-x64"),
        ("windows", "x86_64") => Ok("windows-x64"),
        _ => anyhow::bail!("Unsupported add-on platform"),
    }
}

fn filename_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')
}

fn valid_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name.bytes().all(filename_byte)
        && !is_windows_reserved_name(name)
        && !name.eq_ignore_ascii_case("com0")
        && !name.eq_ignore_ascii_case("lpt0")
}

fn authenticate(bytes: &[u8], pin: &str) -> Result<(Inventory, String)> {
    // Typed deserialization rejects duplicate fields. Round-tripping to a value
    // also rejects serde's alternate positional array representation of structs.
    let envelope: Envelope =
        serde_json::from_slice(bytes).map_err(|_| anyhow::anyhow!("Invalid package envelope"))?;
    ensure!(
        serde_json::to_value(&envelope)? == serde_json::from_slice::<serde_json::Value>(bytes)?,
        "Invalid package shape"
    );
    let inv = envelope.inventory;
    ensure!(inv.publisher == pin, "Untrusted publisher");
    let key = VerifyingKey::from_bytes(&hex(pin)?)
        .map_err(|_| anyhow::anyhow!("Invalid publisher key"))?;
    let signature = Signature::from_bytes(&hex(&envelope.signature)?);
    let signed = signed_bytes(&inv)?;
    key.verify_strict(&signed, &signature)
        .map_err(|_| anyhow::anyhow!("Invalid package signature"))?;
    ensure!(inv.platform == platform()?, "Package target mismatch");
    ensure!(
        (1..=MAX_FILES).contains(&inv.files.len()),
        "Invalid file count"
    );
    let mut remaining = MAX_PAYLOAD;
    let mut names = HashSet::new();
    for file in &inv.files {
        ensure!(
            valid_name(&file.name) && names.insert(file.name.to_ascii_lowercase()),
            "Unsafe or duplicate payload name"
        );
        remaining = remaining
            .checked_sub(file.bytes)
            .context("Package exceeds 64 MiB")?;
    }
    ensure!(
        inv.files.iter().any(|f| f.name == inv.entry && f.bytes > 0),
        "Missing or empty entry"
    );
    Ok((inv, digest(&signed)))
}

// Keep directory handles alive during inspection. Linux uses descriptor-relative
// paths. Windows opens directories without delete sharing and refuses redirection.
struct Installation {
    root: PathBuf,
    _directories: Vec<File>,
}

impl Installation {
    fn open(dir: &Path, workspace: &Path) -> Result<Self> {
        ensure!(
            dir.is_absolute() && workspace.is_dir(),
            "Select an absolute package directory"
        );
        #[cfg(windows)]
        ensure!(
            matches!(dir.components().next(), Some(Component::Prefix(p)) if matches!(
                p.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)
            )),
            "Select a local package"
        );
        let mut root = PathBuf::new();
        let mut directories = Vec::new();
        for part in dir.components() {
            ensure!(
                !matches!(part, Component::ParentDir),
                "Package path contains traversal"
            );
            root.push(part);
            if !matches!(part, Component::Normal(_)) {
                continue;
            }
            let handle = open_regular(&root, true)?;
            #[cfg(target_os = "linux")]
            {
                use std::os::fd::AsRawFd;
                root = PathBuf::from(format!("/proc/self/fd/{}", handle.as_raw_fd()));
            }
            directories.push(handle);
            // The user's home also contains a global .entomatica directory.
            // Only a board database is a project marker.
            for marker in [".git", ".entomatica/board.sqlite3"] {
                ensure!(
                    matches!(root.join(marker).symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound),
                    "Package must be outside projects"
                );
            }
        }
        ensure!(!directories.is_empty(), "Select a package directory");
        let resolved = root.canonicalize()?;
        ensure!(
            !path_inside(&resolved, &workspace.canonicalize()?),
            "Package is in workspace"
        );
        Ok(Self {
            root,
            _directories: directories,
        })
    }

    fn read(&self, name: &str, limit: u64) -> Result<Vec<u8>> {
        let file = open_regular(&self.root.join(name), false)?;
        let size = file.metadata()?.len();
        ensure!(size <= limit, "Oversize package file");
        let mut bytes = Vec::new();
        file.take(limit + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 == size,
            "Package changed during verification"
        );
        Ok(bytes)
    }

    fn check_contents(&self, inv: &Inventory) -> Result<()> {
        let mut expected: HashSet<_> = inv.files.iter().map(|f| f.name.as_str()).collect();
        expected.extend(["manifest.json", "package.json"]);
        for item in fs::read_dir(&self.root)? {
            let name = item?.file_name();
            ensure!(
                name.to_str().is_some_and(|n| expected.remove(n)),
                "Unexpected package content"
            );
        }
        ensure!(expected.is_empty(), "Incomplete package");
        Ok(())
    }
}

fn open_regular(path: &Path, directory: bool) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let flags = if directory {
            libc::O_DIRECTORY
        } else {
            libc::O_NONBLOCK | libc::O_NOCTTY
        };
        options.custom_flags(flags | libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::*;
        options
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(if directory {
                FILE_SHARE_READ | FILE_SHARE_WRITE
            } else {
                FILE_SHARE_READ
            });
    }
    let handle = options.open(path)?;
    let meta = handle.metadata()?;
    ensure!(
        if directory {
            meta.is_dir()
        } else {
            meta.is_file()
        },
        "Invalid package file type"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(directory || meta.nlink() == 1, "Linked package file");
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        ensure!(
            meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "Redirected package path"
        );
        if !directory {
            check_windows_file(&handle, path)?;
        }
    }
    Ok(handle)
}

#[cfg(windows)]
fn check_windows_file(handle: &File, path: &Path) -> Result<()> {
    use std::os::windows::{ffi::OsStrExt, io::AsRawHandle};
    use windows_sys::Win32::{
        Foundation::{ERROR_HANDLE_EOF, INVALID_HANDLE_VALUE},
        Storage::FileSystem::*,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: handle remains open, and the output has the exact Win32 layout.
    let ok = unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut info) };
    ensure!(ok != 0 && info.nNumberOfLinks == 1, "Linked package file");
    let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut data = WIN32_FIND_STREAM_DATA::default();
    let out = std::ptr::from_mut(&mut data).cast();
    // SAFETY: name is NUL terminated. The output buffer outlives both calls.
    let search = unsafe { FindFirstStreamW(name.as_ptr(), FindStreamInfoStandard, out, 0) };
    ensure!(
        search != INVALID_HANDLE_VALUE,
        "Cannot inspect package streams"
    );
    let default_only = data
        .cStreamName
        .starts_with(&"::$DATA\0".encode_utf16().collect::<Vec<_>>());
    // SAFETY: search is a valid enumeration handle, closed exactly once below.
    let another = unsafe { FindNextStreamW(search, out) };
    let last = std::io::Error::last_os_error();
    // SAFETY: search is no longer used after this call.
    unsafe { FindClose(search) };
    ensure!(
        default_only && another == 0 && last.raw_os_error() == Some(ERROR_HANDLE_EOF as i32),
        "Unexpected package streams"
    );
    Ok(())
}

/// The caller must supply a separately pinned publisher key. Repeat immediately
/// before launch and compare the digest with the user's approved identity.
pub(super) fn verify(dir: &Path, workspace: &Path, trusted_key: &str) -> Result<Verified> {
    let package = Installation::open(dir, workspace)?;
    let envelope = package.read("package.json", MAX_BYTES as u64)?;
    let (inventory, digest_id) = authenticate(&envelope, trusted_key)?;
    package.check_contents(&inventory)?;
    let raw = package.read("manifest.json", MAX_BYTES as u64)?;
    ensure!(
        digest(&raw) == inventory.manifest_sha256,
        "Manifest digest mismatch"
    );
    let manifest = inspect(raw.as_slice())?;
    let mut image = None;
    for file in &inventory.files {
        let bytes = package.read(&file.name, file.bytes)?;
        ensure!(
            bytes.len() as u64 == file.bytes && digest(&bytes) == file.sha256,
            "Payload size or digest mismatch"
        );
        if file.name == inventory.entry {
            image = Some(bytes);
        }
    }
    Ok(Verified {
        manifest,
        digest: digest_id,
        publisher: inventory.publisher,
        platform: inventory.platform,
        image: image.context("Missing signed image")?,
    })
}

#[cfg(kani)]
mod proofs {
    #[kani::proof]
    fn payload_names_cannot_escape() {
        let byte: u8 = kani::any();
        if super::filename_byte(byte) {
            assert!(byte.is_ascii_graphic());
            assert!(!matches!(byte, b'.' | b'/' | b'\\' | b':' | 0));
        }
    }
}

#[cfg(all(test, target_arch = "x86_64", any(target_os = "linux", windows)))]
pub(super) fn fixture_image(bytes: &[u8]) -> Result<Vec<u8>> {
    let temp = tempfile::tempdir()?;
    let (dir, workspace, publisher, _, _) = tests::installed(temp.path(), bytes)?;
    Ok(verify(&dir, &workspace, &publisher)?.image)
}

#[cfg(all(test, target_arch = "x86_64", any(target_os = "linux", windows)))]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn encode(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub(super) fn installed(
        root: &Path,
        image: &[u8],
    ) -> Result<(PathBuf, PathBuf, String, Envelope, String)> {
        let workspace = root.join("workspace");
        let dir = root.join("installed");
        fs::create_dir(&workspace)?;
        fs::create_dir(&dir)?;
        let key = SigningKey::from_bytes(&[7; 32]);
        let publisher = encode(key.verifying_key().as_bytes());
        let manifest = include_bytes!("../../docs/counter.json");
        fs::write(dir.join("manifest.json"), manifest)?;
        let mut files = Vec::new();
        for (name, bytes) in [("counter", image), ("data", b"fixture".as_slice())] {
            fs::write(dir.join(name), bytes)?;
            files.push(Payload {
                name: name.into(),
                bytes: bytes.len() as u64,
                sha256: digest(bytes),
            });
        }
        let inventory = Inventory {
            manifest_sha256: digest(manifest),
            publisher: publisher.clone(),
            platform: platform()?.into(),
            entry: "counter".into(),
            files,
        };
        let message = signed_bytes(&inventory)?;
        let envelope = Envelope {
            inventory,
            signature: encode(&key.sign(&message).to_bytes()),
        };
        let path = dir.join("package.json");
        fs::write(&path, serde_json::to_vec_pretty(&envelope)?)?;
        Ok((dir, workspace, publisher, envelope, digest(&message)))
    }

    #[test]
    fn signed_inventory_binds_entry_and_all_files() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let (dir, workspace, publisher, mut envelope, expected) =
            installed(temp.path(), b"synthetic")?;
        let path = dir.join("package.json");
        let checked = verify(&dir, &workspace, &publisher)?;
        assert_eq!(checked.digest, expected);
        assert_eq!(checked.manifest.id, "example.counter");
        assert!(verify(&dir, temp.path(), &publisher).is_err());
        assert!(verify(&dir, &workspace, &"00".repeat(32)).is_err());
        fs::write(dir.join("data"), "changed")?;
        assert!(verify(&dir, &workspace, &publisher).is_err());
        fs::write(dir.join("data"), "fixture")?;
        envelope.inventory.entry = "data".into();
        fs::write(&path, serde_json::to_vec(&envelope)?)?;
        assert!(verify(&dir, &workspace, &publisher).is_err());
        envelope.inventory.entry = "counter".into();
        fs::write(&path, serde_json::to_vec(&envelope)?)?;
        fs::hard_link(dir.join("counter"), temp.path().join("alias"))?;
        assert!(verify(&dir, &workspace, &publisher).is_err());
        fs::write(dir.join("counter"), "different")?;
        assert_eq!(checked.image, b"synthetic");
        Ok(())
    }
}
