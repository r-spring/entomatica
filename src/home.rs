//! Per-user Entomatica home folder: trusted boards, one-time panel keys, provider accounts, and
//! shared client look. Separate from `~/.entomatical` and every provider's own folder.
use crate::{board::Board, util::{fsx, path}, wire};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{env, fs::{self, File, OpenOptions}, io::ErrorKind, path::{Path, PathBuf}};

pub const LOOK_LIMIT: u64 = 512 << 10;

pub fn dir() -> Result<PathBuf> {
    let dir = match env::var_os("ENTOMATICA_HOME").filter(|v| !v.is_empty()) { Some(g) => PathBuf::from(g), None => user()?.join(".entomatica") };
    ensure!(dir.is_absolute(), "ENTOMATICA_HOME must be a full path");
    path::ensure_private_dir(&dir)?;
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
pub fn trusted(db: &Board) -> Result<bool> { Ok(mark(db)?.is_some_and(|(f, p)| fs::read_to_string(f).is_ok_and(|s| s == p))) }
pub fn trust(db: &Board) -> Result<()> {
    if db.pref("board")?.is_none() { db.set_pref("board", &wire::secret()?)?; }
    let (file, project) = mark(db)?.context("This board has no identity")?;
    fs::write(file, project)?;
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

pub fn key_put(key: &str, db: &Board, task: u32) -> Result<()> {
    fs::write(folder("keys")?.join(key), format!("{}\n{task}", db.project.to_string_lossy()))?;
    Ok(())
}
pub fn key_take(key: &str, db: &Board, task: u32) -> Result<bool> {
    ensure!(is_hex32(key), "Invalid start key");
    let (file, wanted) = (folder("keys")?.join(key), format!("{}\n{task}", db.project.to_string_lossy()));
    let ok = fs::read_to_string(&file).is_ok_and(|s| s == wanted);
    if ok { fs::remove_file(&file)?; }
    Ok(ok)
}
#[derive(Serialize, Deserialize, Clone)]
pub struct Account {
    pub name: String, pub provider: String,
    #[serde(default)] pub dir: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")] pub found: bool,
}
pub fn accounts_file() -> Result<PathBuf> { Ok(dir()?.join("accounts.json")) }
pub fn order_file() -> Result<PathBuf> { Ok(dir()?.join("sign-in-order.json")) }
pub fn look_file() -> Result<PathBuf> { Ok(dir()?.join("look.json")) }

fn named() -> Result<Vec<Account>> {
    let f = accounts_file()?;
    if !f.exists() { return Ok(Vec::new()); }
    let mut all: Vec<Account> = serde_json::from_str(&fs::read_to_string(&f)?).with_context(|| format!("{} is not a list of accounts", f.display()))?;
    for a in &mut all { a.found = false; }
    Ok(all)
}

pub fn spelled(dir: &str) -> String {
    let mut p = dir.trim().replace('\\', "/");
    while p.len() > 1 && p.ends_with('/') { p.pop(); }
    if cfg!(windows) { p.to_lowercase() } else { p }
}

fn nameable(name: &str) -> bool { !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.@".contains(c)) }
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
                    all.push(Account { dir: folder.join(&name).to_string_lossy().into_owned(), name, provider: provider.into(), found: true });
                }
            }
        }
    }
    all
}

pub fn order(provider: &str) -> Vec<String> {
    order_file().ok().and_then(|f| fs::read(f).ok()).and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v[provider].as_array().map(|a| a.iter().filter_map(|d| d.as_str().map(str::to_owned)).collect()))
        .unwrap_or_default()
}
pub fn place(order: &[String], dir: &str) -> usize { order.iter().position(|p| p == dir).unwrap_or(usize::MAX) }

pub fn set_order(provider: &str, dirs: &[String]) -> Result<()> {
    let f = order_file()?;
    let mut all = fs::read(&f).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).filter(Value::is_object).unwrap_or_else(|| json!({}));
    all[provider] = json!(dirs);
    fsx::write_json_atomic(&f, &all, true)
}

pub fn accounts() -> Result<Vec<Account>> {
    let mut all = named()?;
    for acct in found() {
        if !all.iter().any(|a| a.provider == acct.provider && (a.name == acct.name || spelled(&a.dir) == spelled(&acct.dir))) { all.push(acct); }
    }
    let mut providers = Vec::new();
    for a in &all { if !providers.contains(&a.provider) { providers.push(a.provider.clone()); } }
    for p in providers {
        let ord = order(&p);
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

pub fn sign_in_new(name: &str, provider: &str) -> Result<PathBuf> {
    ensure!(sign_in_name(name), "Name the sign-in with letters, digits and - _ . @, not starting with a dot and not ending in .lock");
    let folder = own_sign_ins(provider)?;
    ensure!(!accounts()?.iter().any(|a| a.provider == provider && a.name.eq_ignore_ascii_case(name)), "A {provider} account already goes by {name}. Choose another name");
    let made = folder.join(name);
    ensure!(!made.exists(), "{} is already there", made.display());
    path::ensure_private_dir(&made)?;
    Ok(made)
}

pub fn sign_in_made(name: &str, provider: &str) -> Result<PathBuf> {
    let acct = found().into_iter().find(|a| a.name == name && a.provider == provider).context("No such account")?;
    let (folder, own) = (PathBuf::from(&acct.dir), own_sign_ins(provider)?);
    ensure!(
        folder.parent().is_some_and(|p| spelled(&p.to_string_lossy()) == spelled(&own.to_string_lossy())),
        "{name} is a folder this command did not make ({}), so it is left where it is. Sign it out with  entomatica account logout --provider {provider} --account {name},  or move that folder away yourself",
        folder.display()
    );
    Ok(folder)
}

pub fn sign_in_away(name: &str, provider: &str, stamp: u64) -> Result<(PathBuf, PathBuf)> {
    let from = sign_in_made(name, provider)?;
    let to = folder("removed")?.join(format!("{provider}-{name}-{stamp}"));
    ensure!(!to.exists(), "{} is already there", to.display());
    fs::rename(&from, &to).with_context(|| format!("Could not move {}. A program may still be using it: end the sessions on this sign-in first", from.display()))?;
    Ok((from, to))
}

pub fn account(name: &str, provider: &str) -> Result<Account> {
    accounts()?.into_iter().find(|a| a.name == name && a.provider == provider)
        .with_context(|| format!("No {provider} account is named {name}. See  entomatica account list"))
}

pub(crate) fn claude_dir(name: &str) -> Option<PathBuf> {
    let dir = if name.is_empty() { env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from) } else { Some(PathBuf::from(account(name, "claude").ok()?.dir)) };
    dir.filter(|d| !d.as_os_str().is_empty()).or_else(|| user().ok().map(|u| u.join(".claude")))
}

pub fn account_add(account: Account) -> Result<()> {
    ensure!(nameable(&account.name), "Name the account with letters, digits and - _ . @");
    if !account.dir.is_empty() {
        let d = Path::new(&account.dir);
        ensure!(d.is_absolute() && d.is_dir(), "Give the full path of the folder the provider keeps this sign-in in");
    }
    let mut all = named()?;
    ensure!(!all.iter().any(|a| a.name == account.name && a.provider == account.provider), "That account is already listed");
    all.push(Account { found: false, ..account });
    fsx::write_json_atomic(&accounts_file()?, &all, true)
}

pub fn account_forget(name: &str, provider: &str) -> Result<bool> {
    let mut all = named()?;
    let before = all.len();
    all.retain(|a| !(a.name == name && a.provider == provider));
    if all.len() == before { return Ok(false); }
    fsx::write_json_atomic(&accounts_file()?, &all, true)?;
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

fn look_lock() -> Result<File> {
    let f = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(look_file()?.with_extension("lock"))?;
    f.lock()?;
    Ok(f)
}

fn look_write(look: &Value) -> Result<()> {
    let text = serde_json::to_string(look)?;
    ensure!(text.len() as u64 <= LOOK_LIMIT, "A look can be at most 512 KiB");
    fsx::atomic_write(&look_file()?, text.as_bytes())
}

pub fn look_change(change: impl FnOnce(&mut Value) -> Result<()>) -> Result<()> {
    let _one = look_lock()?;
    let mut val = look()?;
    change(&mut val)?;
    look_write(&val)
}

pub fn look_set(from: &Path, allow: impl FnOnce(&[&str]) -> Result<()>) -> Result<()> {
    ensure!(fs::metadata(from).with_context(|| format!("Cannot read {}", from.display()))?.len() <= LOOK_LIMIT, "A look can be at most 512 KiB");
    let bytes = fs::read(from).with_context(|| format!("Cannot read {}", from.display()))?;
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
