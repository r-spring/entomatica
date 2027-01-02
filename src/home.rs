//! Per-user Entomatica home folder: trusted boards, one-time panel keys, provider accounts, and
//! shared client look. Separate from every provider's own folder.
use crate::{board::Board, util::{fsx, path}, wire};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{env, ffi::OsString, fs::{self, File}, io::ErrorKind, path::{Path, PathBuf}, sync::Mutex, time::{Duration, SystemTime}};

pub const LOOK_LIMIT: u64 = 512 << 10;
const KEY_SWEEP_AGE: Duration = Duration::from_secs(600);
const KEY_SWEEP_CAP: usize = 256;

pub fn dir() -> Result<PathBuf> {
    type CacheKey = (Option<OsString>, Option<OsString>, Option<OsString>);
    static DIR_CACHE: Mutex<Option<(CacheKey, PathBuf)>> = Mutex::new(None);
    let key: CacheKey = (
        env::var_os("ENTOMATICA_HOME").filter(|v| !v.is_empty()),
        env::var_os("USERPROFILE").filter(|v| !v.is_empty()),
        env::var_os("HOME").filter(|v| !v.is_empty()),
    );
    let mut guard = DIR_CACHE.lock().ok();
    if let Some((ck, cd)) = guard.as_deref().and_then(Option::as_ref) { if *ck == key { return Ok(cd.clone()); } }
    let dir = match key.0.as_ref() {
        Some(g) => { let c = PathBuf::from(g); ensure!(c.is_absolute(), "ENTOMATICA_HOME must be a full path"); ensure!(!path::is_unc_path(&c), "ENTOMATICA_HOME must be a local path"); c }
        None => user()?.join(".entomatica"),
    };
    ensure!(dir.is_absolute(), "ENTOMATICA_HOME must be a full path");
    path::ensure_private_dir(&dir)?;
    if let Some(slot) = guard.as_deref_mut() { *slot = Some((key, dir.clone())); }
    Ok(dir)
}
pub fn user() -> Result<PathBuf> {
    let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    path::user_home().with_context(|| format!("{name} is not set or not a full path"))
}
pub(crate) fn folder(name: &str) -> Result<PathBuf> { let d = dir()?.join(name); path::ensure_private_dir(&d)?; Ok(d) }
fn is_hex32(s: &str) -> bool { s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()) }
pub(crate) fn mark(db: &Board) -> Result<Option<(PathBuf, String)>> {
    let Some(id) = db.pref("board")? else { return Ok(None); };
    ensure!(is_hex32(&id), "This board's identity is damaged");
    Ok(Some((folder("boards")?.join(id), db.project.to_string_lossy().into_owned())))
}
pub(crate) fn trusted_mark(file: &Path, project: &str) -> bool {
    !path::is_symlink_or_reparse(file)
        && fs::read_to_string(file).is_ok_and(|s| path::norm_key(Path::new(&s)) == path::norm_key(Path::new(project)))
}
pub fn trusted(db: &Board) -> Result<bool> {
    Ok(mark(db)?.is_some_and(|(f, p)| trusted_mark(&f, &p)))
}
pub fn trust(db: &Board) -> Result<()> {
    ensure!(env::var_os("ENTOMATICA_TASK").is_none(), "Only the user can say a board is theirs");
    if db.pref("board")?.is_none() { db.set_pref("board", &wire::secret()?)?; }
    let (file, project) = mark(db)?.context("This board has no identity")?;
    ensure!(!path::is_symlink_or_reparse(&file), "Refusing to write symlinked board trust file");
    fsx::atomic_write_private(&file, project.as_bytes())?;
    Ok(())
}

pub fn require(db: &Board) -> Result<()> {
    if trusted(db)? { return Ok(()); }
    bail!(
        "This board is not marked as yours on this computer, so nothing is started from what it stores. \
         A board made by the first version of the command, or one that came with a repository, has no mark. \
         Look over its tasks with  entomatica list  and  entomatica show ID,  then run  entomatica trust"
    )
}

pub(crate) fn list_trusted_boards() -> Result<Vec<(String, PathBuf)>> {
    let mut boards = Vec::new();
    for entry in fs::read_dir(folder("boards")?)? {
        let Ok(entry) = entry else { continue };
        let file = entry.path();
        if path::is_symlink_or_reparse(&file) || !file.is_file() { continue; }
        let Some(board_id) = entry.file_name().into_string().ok().filter(|n| is_hex32(n)) else { continue };
        let Ok(raw) = fs::read_to_string(&file) else { continue };
        if raw.is_empty() || !trusted_mark(&file, &raw) { continue; }
        let project = PathBuf::from(&raw);
        if !project.is_dir() { continue; }
        boards.push((board_id, project));
    }
    boards.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(boards)
}

pub(crate) fn addons_data_dir(id: &str) -> Result<PathBuf> {
    ensure!(
        !id.is_empty()
            && id.len() <= 64
            && !id.contains("..")
            && !id.starts_with('.')
            && !id.ends_with('.')
            && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-'),
        "Invalid add-on ID"
    );
    let data_root = folder("addons")?.join("data");
    path::ensure_private_dir(&data_root)?;
    let dir = data_root.join(id);
    ensure!(!path::is_symlink_or_reparse(&dir), "Refusing to use symlinked add-on data folder");
    path::ensure_private_dir(&dir)?;
    Ok(dir)
}

fn sweep_expired_keys(keys_dir: &Path) {
    let now = SystemTime::now();
    let Ok(rd) = fs::read_dir(keys_dir) else { return };
    for entry in rd.flatten().take(KEY_SWEEP_CAP) {
        let p = entry.path();
        if path::is_symlink_or_reparse(&p) { continue; }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() { continue; }
        if meta.modified().ok().and_then(|m| now.duration_since(m).ok()).is_some_and(|age| age > KEY_SWEEP_AGE) {
            let _ = fs::remove_file(&p);
        }
    }
}

pub fn key_put(key: &str, db: &Board, task: u32) -> Result<()> {
    ensure!(is_hex32(key), "Invalid start key");
    let keys_dir = folder("keys")?;
    sweep_expired_keys(&keys_dir);
    let file = keys_dir.join(key);
    ensure!(!path::is_symlink_or_reparse(&file), "Refusing to write symlinked start key");
    fsx::atomic_write_private(&file, format!("{}\n{task}", db.project.to_string_lossy()).as_bytes())?;
    Ok(())
}
pub fn key_take(key: &str, db: &Board, task: u32) -> Result<bool> {
    ensure!(is_hex32(key), "Invalid start key");
    let file = folder("keys")?.join(key);
    if path::is_symlink_or_reparse(&file) { return Ok(false); }
    let wanted_proj = path::norm_key(&db.project);
    let wanted_task = task.to_string();
    let ok = fs::read_to_string(&file).is_ok_and(|s| {
        s.rsplit_once('\n')
            .is_some_and(|(p, t)| path::norm_key(Path::new(p)) == wanted_proj && t.trim() == wanted_task)
    });
    if ok { fs::remove_file(&file)?; }
    Ok(ok)
}

fn token_file(board_id: &str, task: u32, attempt: u32) -> Result<PathBuf> {
    ensure!(is_hex32(board_id), "Invalid board identity");
    Ok(folder("tokens")?.join(format!("{board_id}-{task}-{attempt}")))
}

pub(crate) fn token_put(board_id: &str, task: u32, attempt: u32, token: &str) -> Result<()> {
    let file = token_file(board_id, task, attempt)?;
    ensure!(!path::is_symlink_or_reparse(&file), "Refusing to write symlinked session token");
    fsx::atomic_write_private(&file, token.as_bytes())
}

pub(crate) fn token_get(board_id: &str, task: u32, attempt: u32) -> Result<Option<String>> {
    ensure!(is_hex32(board_id), "Invalid board identity");
    let tokens = dir()?.join("tokens");
    if path::is_symlink_or_reparse(&tokens) || !tokens.is_dir() { return Ok(None); }
    let file = tokens.join(format!("{board_id}-{task}-{attempt}"));
    match fsx::read_regular_utf8_capped(&file, 4096, "session token") {
        Ok(s) => Ok(Some(s.trim().to_owned()).filter(|v| !v.is_empty())),
        Err(e) if e.chain().any(|c| c.downcast_ref::<std::io::Error>().is_some_and(|ioe| ioe.kind() == ErrorKind::NotFound)) => Ok(None),
        Err(_) if path::is_symlink_or_reparse(&file) => Ok(None),
        Err(e) => Err(e),
    }
}

pub(crate) fn token_remove(board_id: &str, task: u32, attempt: Option<u32>) {
    if !is_hex32(board_id) { return; }
    let Ok(root) = dir() else { return };
    let tokens = root.join("tokens");
    if path::is_symlink_or_reparse(&tokens) || !tokens.is_dir() { return; }
    if let Some(att) = attempt {
        let _ = fsx::remove_if_exists(&tokens.join(format!("{board_id}-{task}-{att}")));
    } else {
        let prefix = format!("{board_id}-{task}-");
        if let Ok(rd) = fs::read_dir(&tokens) {
            for e in rd.flatten().take(128) {
                if e.file_name().to_str().is_some_and(|n| n.starts_with(&prefix)) {
                    let _ = fs::remove_file(e.path());
                }
            }
        }
    }
}
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct Account {
    pub name: String, pub provider: String,
    #[serde(default)] pub dir: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")] pub found: bool,
    /// Removed from account choices. Existing tasks can still resolve this name.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")] pub hidden: bool,
}
impl Account {
    fn same_folder(&self, other: &Account) -> bool { self.provider == other.provider && spelled(&self.dir) == spelled(&other.dir) }
}
pub fn accounts_file() -> Result<PathBuf> { Ok(dir()?.join("accounts.json")) }
pub fn order_file() -> Result<PathBuf> { Ok(dir()?.join("sign-in-order.json")) }
pub fn look_file() -> Result<PathBuf> { Ok(dir()?.join("look.json")) }

fn named() -> Result<Vec<Account>> {
    let f = accounts_file()?;
    if !f.try_exists()? { return Ok(Vec::new()); }
    let mut all: Vec<Account> = serde_json::from_str(&fs::read_to_string(&f)?).with_context(|| format!("{} is not a list of accounts", f.display()))?;
    // The only stored "found" entries are filters for discovery, never folder definitions.
    for a in &mut all { if !a.hidden { a.found = false; } }
    Ok(all)
}

pub fn spelled(dir: &str) -> String {
    let mut p = dir.trim().replace('\\', "/");
    while p.len() > 1 && p.ends_with('/') { p.pop(); }
    if cfg!(windows) { p.to_lowercase() } else { p }
}

fn nameable(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.ends_with('.')
        && !path::is_windows_reserved_name(name)
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.@+".contains(c))
}
pub fn sign_in_name(name: &str) -> bool { nameable(name) && !name.starts_with('.') && !name.to_ascii_lowercase().ends_with(".lock") }

pub fn sign_in_folders(provider: &str) -> Vec<PathBuf> {
    if !matches!(provider, "claude" | "codex" | "grok") { return Vec::new(); }
    let mut out = Vec::new();
    if let Ok(own) = dir() { out.push(own.join("sign-ins").join(provider)); }
    if let Ok(u) = user() { out.push(u.join(format!(".{provider}-accounts"))); }
    out
}

fn found() -> Vec<Account> {
    let mut all: Vec<Account> = Vec::new();
    for provider in ["claude", "codex", "grok"] {
        for folder in sign_in_folders(provider) {
            let mut names: Vec<String> = fs::read_dir(&folder).into_iter().flatten().flatten()
                .filter(|e| e.file_type().is_ok_and(|k| k.is_dir()))
                .filter_map(|e| e.file_name().into_string().ok()).filter(|n| sign_in_name(n)).collect();
            names.sort();
            for name in names {
                if !all.iter().any(|a| a.provider == provider && a.name == name) {
                    all.push(Account { dir: folder.join(&name).to_string_lossy().into_owned(), name, provider: provider.into(), found: true, hidden: false });
                }
            }
        }
    }
    all
}

pub(crate) fn read_orders() -> Value {
    order_file().ok().and_then(|f| fs::read(f).ok()).and_then(|b| serde_json::from_slice::<Value>(&b).ok()).unwrap_or(Value::Null)
}
pub(crate) fn order_from(all: &Value, provider: &str) -> Vec<String> {
    all.get(provider).and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|d| d.as_str().map(str::to_owned)).collect())
        .unwrap_or_default()
}
pub fn place(order: &[String], dir: &str) -> usize { order.iter().position(|p| p == dir).unwrap_or(usize::MAX) }

fn file_lock(path: &Path) -> Result<File> {
    let lock_path = path.with_extension("lock");
    ensure!(!path::is_symlink_or_reparse(&lock_path), "Refusing to use symlinked lock file {}", lock_path.display());
    let f = fsx::open_private_options().read(true).write(true).create(true).truncate(false).open(&lock_path)?;
    f.lock()?;
    Ok(f)
}

pub fn set_order(provider: &str, dirs: &[String]) -> Result<()> {
    let f = order_file()?;
    let _one = file_lock(&f)?;
    let mut all = fs::read(&f).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).filter(Value::is_object).unwrap_or_else(|| json!({}));
    all[provider] = json!(dirs);
    fsx::write_json_atomic_private(&f, &all, true)
}

// Resolve hidden discoveries against today's folders. A moved folder must not be recreated
// from a stale record. A user-supplied name, even when hidden, still takes its folder's place.
fn with_discoveries(stored: Vec<Account>) -> Vec<Account> {
    let (hidden, mut all): (Vec<_>, Vec<_>) = stored.into_iter().partition(|a| a.found);
    for mut acct in found() {
        if all.iter().any(|a| a.same_folder(&acct) || (a.provider == acct.provider && a.name == acct.name)) { continue; }
        acct.hidden = hidden.iter().any(|a| a.same_folder(&acct));
        all.push(acct);
    }
    all
}

pub(crate) fn all_accounts() -> Result<Vec<Account>> { Ok(with_discoveries(named()?)) }

pub fn hidden_accounts() -> Result<Vec<Account>> {
    Ok(all_accounts()?.into_iter().filter(|a| a.hidden && (a.dir.is_empty() || Path::new(&a.dir).is_dir())).collect())
}

pub fn accounts() -> Result<Vec<Account>> {
    let mut all = all_accounts()?;
    all.retain(|a| !a.hidden);
    let mut providers = Vec::new();
    for a in &all { if !providers.contains(&a.provider) { providers.push(a.provider.clone()); } }
    let orders = read_orders();
    for p in providers {
        let ord = order_from(&orders, &p);
        if ord.is_empty() { continue; }
        let slots: Vec<usize> = (0..all.len()).filter(|&i| all[i].provider == p).collect();
        let mut theirs: Vec<Account> = slots.iter().map(|&i| all[i].clone()).collect();
        theirs.sort_by_key(|a| place(&ord, &spelled(&a.dir)));
        for (slot, a) in slots.into_iter().zip(theirs) { all[slot] = a; }
    }
    Ok(all)
}

fn own_sign_ins(provider: &str) -> Result<PathBuf> {
    ensure!(matches!(provider, "claude" | "codex" | "grok"), "{provider} has one sign-in for the whole computer, so it takes no other");
    Ok(dir()?.join("sign-ins").join(provider))
}

fn check_new_name(name: &str) -> Result<()> {
    ensure!(sign_in_name(name) && !name.starts_with('-') && name.len() <= 100, "Use up to 100 letters, digits or - _ . @ +. Avoid reserved names, a leading dot or dash, and a trailing dot or .lock");
    Ok(())
}

/// Return the actual account (including the original capitalization) and whether it was restored.
/// Restore alone must never create an empty replacement for a folder that has gone away.
pub fn sign_in_new(name: &str, provider: &str, restore_only: bool) -> Result<(Account, bool)> {
    let f = accounts_file()?;
    let _one = file_lock(&f)?;
    let mut stored = named()?;
    let matches: Vec<_> = with_discoveries(stored.clone()).into_iter()
        .filter(|a| a.provider == provider && a.name.eq_ignore_ascii_case(name)).collect();
    let existing = match matches.as_slice() {
        [] => None,
        [only] => Some(only),
        many => Some(many.iter().find(|a| a.name == name).context("More than one account matches. Use the exact capitalization")?),
    };
    if let Some(back) = existing {
        ensure!(back.hidden, "A {provider} account already goes by {}. Choose Sign in on that account or use another name", back.name);
        ensure!(back.dir.is_empty() || Path::new(&back.dir).is_dir(), "The folder for {} is no longer available", back.name);
        stored.retain(|a| !a.found || !a.same_folder(back));
        for a in &mut stored {
            if !a.found && a.provider == provider && a.name == back.name { a.hidden = false; }
        }
        fsx::write_json_atomic_private(&f, &stored, true)?;
        return Ok((Account { hidden: false, ..back.clone() }, true));
    }
    ensure!(!restore_only, "No removed {provider} account named {name} is available to restore");
    check_new_name(name)?;
    let folder = own_sign_ins(provider)?;
    let made = folder.join(name);
    ensure!(!made.try_exists()?, "{} is already there", made.display());
    path::ensure_private_dir(&dir()?.join("sign-ins"))?;
    path::ensure_private_dir(&folder)?;
    let account = Account { name: name.into(), provider: provider.into(), dir: made.to_string_lossy().into_owned(), found: true, hidden: false };
    let before = stored.len();
    stored.retain(|a| !a.found || !a.same_folder(&account));
    if stored.len() != before { fsx::write_json_atomic_private(&f, &stored, true)?; }
    path::ensure_private_dir(&made)?;
    Ok((account, false))
}

/// Keep a named account's mapping, or remember to skip a discovered folder.
pub fn sign_in_hide(account: &Account) -> Result<()> {
    let f = accounts_file()?;
    let _one = file_lock(&f)?;
    let mut all = named()?;
    if account.found {
        if all.iter().any(|a| a.found && a.same_folder(account)) { return Ok(()); }
        all.push(Account { hidden: true, ..account.clone() });
    } else {
        let alias = all.iter_mut().find(|a| !a.found && a.name == account.name && a.same_folder(account))
            .context("The account changed. Refresh Accounts and try again")?;
        alias.hidden = true;
    }
    fsx::write_json_atomic_private(&f, &all, true)
}

/// Only folders in Entomatica's own sign-in directory can be archived.
pub fn sign_in_made(account: &Account) -> Result<bool> {
    if !account.found || !sign_in_name(&account.name) { return Ok(false); }
    let own = own_sign_ins(&account.provider)?;
    let from = own.join(&account.name);
    Ok(Path::new(&account.dir) == from && !path::is_symlink_or_reparse(&from)
        && !path::is_symlink_or_reparse(&own) && !path::is_symlink_or_reparse(&dir()?.join("sign-ins")))
}

pub fn sign_in_away(account: &Account, stamp: u64) -> Result<PathBuf> {
    let _one = file_lock(&accounts_file()?)?;
    ensure!(self::account(&account.name, &account.provider)? == *account, "The account changed. Refresh Accounts and try again");
    ensure!(sign_in_made(account)?, "Only a folder Entomatica made can be archived");
    let from = Path::new(&account.dir);
    let to = folder("removed")?.join(format!("{}-{}-{stamp}", account.provider, account.name));
    ensure!(!to.try_exists()? && !path::is_symlink_or_reparse(&to), "{} is already there", to.display());
    fs::rename(from, &to).with_context(|| format!("Could not move {}. A program may still be using it: end the sessions on this sign-in first", from.display()))?;
    Ok(to)
}

pub fn account(name: &str, provider: &str) -> Result<Account> {
    // One taken off the list still answers to its name, so the tasks already on it keep their conversations.
    all_accounts()?.into_iter().find(|a| a.name == name && a.provider == provider)
        .with_context(|| format!("No {provider} account is named {name}. See  entomatica account list"))
}

/// The named sign-in this process itself runs on, when its environment points a provider at one.
pub(crate) fn account_here(provider: &str) -> Option<String> {
    let dir = env::var(crate::provider::sign_in(provider).0).ok().filter(|d| !d.trim().is_empty())?;
    all_accounts().ok()?.into_iter().find(|a| a.provider == provider && !a.dir.is_empty() && spelled(&a.dir) == spelled(&dir)).map(|a| a.name)
}

pub(crate) fn claude_dir(name: &str) -> Option<PathBuf> {
    let dir = if name.is_empty() { env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from) } else { Some(PathBuf::from(account(name, "claude").ok()?.dir)) };
    dir.filter(|d| !d.as_os_str().is_empty()).or_else(|| user().ok().map(|u| u.join(".claude")))
}

pub fn account_add(account: Account) -> Result<()> {
    check_new_name(&account.name)?;
    ensure!(crate::provider::PROVIDERS.contains(&account.provider.as_str()), "Unknown provider {}", account.provider);
    if !account.dir.is_empty() {
        let d = Path::new(&account.dir);
        ensure!(d.is_absolute() && !path::is_unc_path(d) && d.is_dir(), "Give the full local path of the folder the provider keeps this sign-in in");
    }
    let f = accounts_file()?;
    let _one = file_lock(&f)?;
    let mut all = named()?;
    ensure!(!all.iter().any(|a| !a.found && a.name == account.name && a.provider == account.provider), "That name is already in use. Check account list and account list --hidden");
    all.retain(|a| !a.found || !a.same_folder(&account));
    all.push(Account { found: false, hidden: false, ..account });
    fsx::write_json_atomic_private(&f, &all, true)
}

pub fn account_forget(name: &str, provider: &str) -> Result<bool> {
    let f = accounts_file()?;
    let _one = file_lock(&f)?;
    let mut all = named()?;
    let before = all.len();
    all.retain(|a| a.found || !(a.name == name && a.provider == provider));
    if all.len() == before { return Ok(false); }
    fsx::write_json_atomic_private(&f, &all, true)?;
    Ok(true)
}

pub fn look() -> Result<Value> {
    let f = look_file()?;
    if !f.exists() { return Ok(json!({})); }
    let mut val: Value = serde_json::from_slice(&fs::read(&f)?).with_context(|| format!("{} is not JSON", f.display()))?;
    ensure!(val.is_object(), "{} is not a JSON object", f.display());
    crate::look::carry_over(&mut val);
    Ok(val)
}

fn look_lock() -> Result<File> { file_lock(&look_file()?) }

fn look_write(look: &Value) -> Result<()> {
    let text = serde_json::to_string(look)?;
    ensure!(text.len() as u64 <= LOOK_LIMIT, "A look can be at most 512 KiB");
    fsx::atomic_write_private(&look_file()?, text.as_bytes())
}

pub fn look_change(change: impl FnOnce(&mut Value) -> Result<()>) -> Result<()> {
    let _one = look_lock()?;
    let mut val = look()?;
    change(&mut val)?;
    look_write(&val)
}

pub fn look_set(from: &Path, allow: impl FnOnce(&[&str]) -> Result<()>) -> Result<()> {
    let bytes = fsx::read_capped(from, LOOK_LIMIT as usize + 1).with_context(|| format!("Cannot read {}", from.display()))?;
    ensure!(bytes.len() as u64 <= LOOK_LIMIT, "A look can be at most 512 KiB");
    let mut new: Value = serde_json::from_slice(&bytes).context("A look must be a JSON object")?;
    ensure!(new.is_object(), "A look must be a JSON object");
    crate::look::carry_over(&mut new);
    let _one = look_lock()?;
    let was = look().unwrap_or_else(|_| json!({}));
    allow(&crate::look::check(&new, &was)?)?;
    look_write(&new)
}

pub fn look_reset() -> Result<bool> {
    let _one = look_lock()?;
    match fs::remove_file(look_file()?) { Ok(()) => Ok(true), Err(e) if e.kind() == ErrorKind::NotFound => Ok(false), Err(e) => Err(e.into()) }
}
