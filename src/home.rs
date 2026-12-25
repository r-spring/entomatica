//! The user's own Entomatica folder, outside every project: which boards this user has started
//! on this computer, the one-time keys for panel starts, the list of provider accounts, and the
//! look every client shares. It is separate from the original app's `~/.entomatical` and from
//! every provider's own folder.
use crate::board::Board;
use crate::wire;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

pub fn dir() -> Result<PathBuf> {
    let dir = match env::var_os("ENTOMATICA_HOME").filter(|v| !v.is_empty()) {
        Some(given) => PathBuf::from(given),
        None => user()?.join(".entomatica"),
    };
    ensure!(dir.is_absolute(), "ENTOMATICA_HOME must be a full path");
    make(&dir)?;
    Ok(dir)
}

pub fn user() -> Result<PathBuf> {
    let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = PathBuf::from(env::var_os(name).with_context(|| format!("{name} is not set"))?);
    ensure!(home.is_absolute(), "{name} must be a full path");
    Ok(home)
}

fn make(dir: &Path) -> Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .with_context(|| format!("Cannot create {}", dir.display()))
}

pub(crate) fn folder(name: &str) -> Result<PathBuf> {
    let dir = dir()?.join(name);
    make(&dir)?;
    Ok(dir)
}

// A board file can arrive with a repository. What it holds is only data until this user has said,
// on this computer, that the board is theirs: `init` says so, and `trust` says so for a board that
// came from elsewhere. Until then the command starts no provider from the board's stored settings.
fn mark(db: &Board) -> Result<Option<(PathBuf, String)>> {
    let Some(id) = db.pref("board")? else {
        return Ok(None);
    };
    ensure!(
        id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit()),
        "This board's identity is damaged"
    );
    Ok(Some((
        folder("boards")?.join(id),
        db.project.to_string_lossy().into_owned(),
    )))
}

pub fn trusted(db: &Board) -> Result<bool> {
    Ok(match mark(db)? {
        Some((file, project)) => fs::read_to_string(file).is_ok_and(|saved| saved == project),
        None => false,
    })
}

pub fn trust(db: &Board) -> Result<()> {
    if db.pref("board")?.is_none() {
        db.set_pref("board", &wire::secret()?)?;
    }
    let (file, project) = mark(db)?.context("This board has no identity")?;
    fs::write(file, project)?;
    Ok(())
}

pub fn require(db: &Board) -> Result<()> {
    if trusted(db)? {
        return Ok(());
    }
    bail!(
        "This board is not marked as yours on this computer, so nothing is started from what it stores. \
         A board made by the first version of the command, or one that came with a repository, has no mark. \
         Look over its tasks with  entomatica list  and  entomatica show ID,  then run  entomatica trust"
    )
}

/// Leave the key for one panel start where only this user's own programs can find it. The ticket
/// in the board names the key. The wrapper that a provider's panel runs honours a ticket only when
/// the key is here, and uses it up.
pub fn key_put(key: &str, db: &Board, task: u32) -> Result<()> {
    fs::write(
        folder("keys")?.join(key),
        format!("{}\n{task}", db.project.to_string_lossy()),
    )?;
    Ok(())
}

pub fn key_take(key: &str, db: &Board, task: u32) -> Result<bool> {
    ensure!(
        key.len() == 32 && key.chars().all(|c| c.is_ascii_hexdigit()),
        "Invalid start key"
    );
    let file = folder("keys")?.join(key);
    let wanted = format!("{}\n{task}", db.project.to_string_lossy());
    let matches = fs::read_to_string(&file).is_ok_and(|saved| saved == wanted);
    if matches {
        fs::remove_file(&file)?;
    }
    Ok(matches)
}

/// A sign-in with a provider: a name, and the folder the provider's own program stores that
/// sign-in in. The command points the program at the folder and asks the program about it. It
/// never reads or writes inside the folder itself.
#[derive(Serialize, Deserialize, Clone)]
pub struct Account {
    pub name: String,
    pub provider: String,
    /// Empty for the provider's default folder.
    #[serde(default)]
    pub dir: String,
    /// Found in a folder of sign-ins and going by its folder's name, not named by the user.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub found: bool,
}

pub fn accounts_file() -> Result<PathBuf> {
    Ok(dir()?.join("accounts.json"))
}

// The accounts the user named.
fn named() -> Result<Vec<Account>> {
    let file = accounts_file()?;
    if !file.exists() {
        return Ok(Vec::new());
    }
    let mut all: Vec<Account> = serde_json::from_str(&fs::read_to_string(&file)?)
        .with_context(|| format!("{} is not a list of accounts", file.display()))?;
    for account in &mut all {
        account.found = false;
    }
    Ok(all)
}

/// One spelling of a folder, so that the same sign-in is found again however it was written.
pub fn spelled(dir: &str) -> String {
    let mut plain = dir.trim().replace('\\', "/");
    while plain.len() > 1 && plain.ends_with('/') {
        plain.pop();
    }
    if cfg!(windows) {
        plain = plain.to_lowercase();
    }
    plain
}

fn nameable(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.@".contains(c))
}

/// The folders a provider's extra sign-ins are looked for in: the one this command makes its own
/// in, then the one the original app and the providers' guides use (`~/.claude-accounts`,
/// `~/.codex-accounts`, `~/.grok-accounts`). A provider with one sign-in for the whole computer
/// has none.
pub fn sign_in_folders(provider: &str) -> Vec<PathBuf> {
    if !matches!(provider, "claude" | "codex" | "grok") {
        return Vec::new();
    }
    let mut folders = Vec::new();
    if let Ok(own) = dir() {
        folders.push(own.join("sign-ins").join(provider));
    }
    if let Ok(user) = user() {
        folders.push(user.join(format!(".{provider}-accounts")));
    }
    folders
}

/// Whether a folder's name can be a sign-in's. A name that ends in `.lock` is what a program
/// leaves beside a sign-in while it writes it, and one that starts with a dot is kept out of
/// sight on purpose. Neither is a sign-in.
pub fn sign_in_name(name: &str) -> bool {
    nameable(name) && !name.starts_with('.') && !name.to_ascii_lowercase().ends_with(".lock")
}

// The sign-ins found by looking: each folder inside a folder of sign-ins. Only the names of the
// folders are read, never what is in them.
fn found() -> Vec<Account> {
    let mut all: Vec<Account> = Vec::new();
    for provider in ["claude", "codex", "grok"] {
        for folder in sign_in_folders(provider) {
            let mut names: Vec<String> = fs::read_dir(&folder)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                .filter_map(|entry| entry.file_name().into_string().ok())
                .filter(|name| sign_in_name(name))
                .collect();
            names.sort();
            for name in names {
                // The first folder of sign-ins that has a name keeps it.
                if all.iter().any(|a| a.provider == provider && a.name == name) {
                    continue;
                }
                all.push(Account {
                    dir: folder.join(&name).to_string_lossy().into_owned(),
                    name,
                    provider: provider.to_owned(),
                    found: true,
                });
            }
        }
    }
    all
}

/// The order the user put each provider's sign-ins in: their folders in one spelling, the one
/// tried first standing first. It is kept by folder, so a sign-in keeps its place whatever it is
/// called.
pub fn order_file() -> Result<PathBuf> {
    Ok(dir()?.join("sign-in-order.json"))
}

/// One provider's sign-ins in the order the user gave. Empty when they gave none.
pub fn order(provider: &str) -> Vec<String> {
    let read = || -> Option<Vec<String>> {
        let all: serde_json::Value = serde_json::from_slice(&fs::read(order_file().ok()?).ok()?).ok()?;
        Some(all[provider].as_array()?.iter().filter_map(|dir| dir.as_str().map(str::to_owned)).collect())
    };
    read().unwrap_or_default()
}

/// Where a sign-in's folder stands in an order. One the order does not name comes after all that
/// it does, and keeps the place it had among the others like it.
pub fn place(order: &[String], dir: &str) -> usize {
    order.iter().position(|placed| placed == dir).unwrap_or(usize::MAX)
}

/// Keep one provider's order. The other providers' are left as they are.
pub fn set_order(provider: &str, dirs: &[String]) -> Result<()> {
    let file = order_file()?;
    let mut all = fs::read(&file)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    all[provider] = serde_json::json!(dirs);
    let fresh = file.with_extension("json.new");
    fs::write(&fresh, serde_json::to_string_pretty(&all)?)?;
    fs::rename(fresh, file)?;
    Ok(())
}

/// Every account a task can run on: the ones the user named, then the sign-ins found by looking
/// that no name of theirs already stands for. Each provider's stand in the order the user gave.
pub fn accounts() -> Result<Vec<Account>> {
    let mut all = named()?;
    for account in found() {
        let taken = all.iter().any(|a| {
            a.provider == account.provider
                && (a.name == account.name || spelled(&a.dir) == spelled(&account.dir))
        });
        if !taken {
            all.push(account);
        }
    }
    // A provider's accounts change places among themselves only, so a list with no order kept
    // is exactly as it was.
    let mut providers: Vec<String> = Vec::new();
    for account in &all {
        if !providers.contains(&account.provider) {
            providers.push(account.provider.clone());
        }
    }
    for provider in providers {
        let order = order(&provider);
        if order.is_empty() {
            continue;
        }
        let slots: Vec<usize> = (0..all.len()).filter(|i| all[*i].provider == provider).collect();
        let mut theirs: Vec<Account> = slots.iter().map(|i| all[*i].clone()).collect();
        theirs.sort_by_key(|account| place(&order, &spelled(&account.dir)));
        for (slot, account) in slots.into_iter().zip(theirs) {
            all[slot] = account;
        }
    }
    Ok(all)
}

/// The folder this command makes a provider's new sign-ins in. None for a provider that has one
/// sign-in for the whole computer.
fn own_sign_ins(provider: &str) -> Result<PathBuf> {
    ensure!(
        matches!(provider, "claude" | "codex" | "grok"),
        "{provider} has one sign-in for the whole computer, so it takes no other"
    );
    Ok(dir()?.join("sign-ins").join(provider))
}

/// Make an empty folder for a new sign-in, which is listed from then on by its name. Signing in
/// is the provider's own program's to do.
pub fn sign_in_new(name: &str, provider: &str) -> Result<PathBuf> {
    ensure!(
        sign_in_name(name),
        "Name the sign-in with letters, digits and - _ . @, not starting with a dot and not ending in .lock"
    );
    let folder = own_sign_ins(provider)?;
    // A name already in use would quietly point every task that names it at this empty folder.
    ensure!(
        !accounts()?.iter().any(|a| a.provider == provider && a.name.eq_ignore_ascii_case(name)),
        "A {provider} account already goes by {name}. Choose another name"
    );
    let made = folder.join(name);
    ensure!(!made.exists(), "{} is already there", made.display());
    make(&made)?;
    Ok(made)
}

/// The found sign-in of this name, when its folder is one this command made: one that stands
/// directly in this command's own folder of sign-ins. A folder found anywhere else is not this
/// command's to move.
pub fn sign_in_made(name: &str, provider: &str) -> Result<PathBuf> {
    let account = found()
        .into_iter()
        .find(|a| a.name == name && a.provider == provider)
        .context("No such account")?;
    let folder = PathBuf::from(&account.dir);
    let own = own_sign_ins(provider)?;
    let inside = folder
        .parent()
        .is_some_and(|parent| spelled(&parent.to_string_lossy()) == spelled(&own.to_string_lossy()));
    ensure!(
        inside,
        "{name} is a folder this command did not make ({}), so it is left where it is. Sign it out with  entomatica account logout --provider {provider} --account {name},  or move that folder away yourself",
        folder.display()
    );
    Ok(folder)
}

/// Move a sign-in folder this command made out of the folder of sign-ins, whole, to where it can
/// be brought back from. Says where it went.
pub fn sign_in_away(name: &str, provider: &str, stamp: u64) -> Result<(PathBuf, PathBuf)> {
    let from = sign_in_made(name, provider)?;
    let to = folder("removed")?.join(format!("{provider}-{name}-{stamp}"));
    ensure!(!to.exists(), "{} is already there", to.display());
    fs::rename(&from, &to).with_context(|| {
        format!(
            "Could not move {}. A program may still be using it: end the sessions on this sign-in first",
            from.display()
        )
    })?;
    Ok((from, to))
}

pub fn account(name: &str, provider: &str) -> Result<Account> {
    accounts()?
        .into_iter()
        .find(|a| a.name == name && a.provider == provider)
        .with_context(|| {
            format!("No {provider} account is named {name}. See  entomatica account list")
        })
}

/// The folder Claude Code keeps a sign-in, its settings and its conversations in: the named
/// account's, or with no name the one Claude Code itself takes.
pub(crate) fn claude_dir(name: &str) -> Option<PathBuf> {
    let dir = if name.is_empty() {
        env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from)
    } else {
        Some(PathBuf::from(account(name, "claude").ok()?.dir))
    };
    dir.filter(|dir| !dir.as_os_str().is_empty())
        .or_else(|| user().ok().map(|user| user.join(".claude")))
}

pub fn account_add(account: Account) -> Result<()> {
    ensure!(
        nameable(&account.name),
        "Name the account with letters, digits and - _ . @"
    );
    if !account.dir.is_empty() {
        let dir = Path::new(&account.dir);
        ensure!(
            dir.is_absolute() && dir.is_dir(),
            "Give the full path of the folder the provider keeps this sign-in in"
        );
    }
    let mut all = named()?;
    ensure!(
        !all.iter()
            .any(|a| a.name == account.name && a.provider == account.provider),
        "That account is already listed"
    );
    all.push(Account { found: false, ..account });
    save(&all)
}

/// Forget a name the user gave. Says whether there was one: a sign-in that was found by looking
/// is not a name, and is its caller's to deal with.
pub fn account_forget(name: &str, provider: &str) -> Result<bool> {
    let mut all = named()?;
    let before = all.len();
    all.retain(|a| !(a.name == name && a.provider == provider));
    if all.len() == before {
        return Ok(false);
    }
    save(&all)?;
    Ok(true)
}

fn save(all: &[Account]) -> Result<()> {
    let file = accounts_file()?;
    let fresh = file.with_extension("json.new");
    fs::write(&fresh, serde_json::to_string_pretty(all)?)?;
    fs::rename(fresh, file)?;
    Ok(())
}

/// The largest look the command keeps. Colours and a few layouts are far smaller.
pub const LOOK_LIMIT: u64 = 512 << 10;

/// How every board and client looks: one JSON object the clients write and read. The command keeps
/// it, and knows of what is in it only the parts of the board that can be shown, hidden or set
/// (`look.rs`).
pub fn look_file() -> Result<PathBuf> {
    Ok(dir()?.join("look.json"))
}

/// The stored look, or an empty object when there is none.
pub fn look() -> Result<serde_json::Value> {
    let file = look_file()?;
    if !file.exists() {
        return Ok(serde_json::json!({}));
    }
    let mut look: serde_json::Value = serde_json::from_slice(&fs::read(&file)?)
        .with_context(|| format!("{} is not JSON", file.display()))?;
    ensure!(look.is_object(), "{} is not a JSON object", file.display());
    crate::look::carry_over(&mut look);
    Ok(look)
}

// Changes to the look are made one after the other, so that none of two at once is lost.
fn look_lock() -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(look_file()?.with_extension("lock"))?;
    file.lock()?;
    Ok(file)
}

// A reader never sees half of one.
fn look_write(look: &serde_json::Value) -> Result<()> {
    let text = serde_json::to_string(look)?;
    ensure!(text.len() as u64 <= LOOK_LIMIT, "A look can be at most 512 KiB");
    let file = look_file()?;
    let fresh = file.with_extension("json.new");
    fs::write(&fresh, text)?;
    fs::rename(fresh, file)?;
    Ok(())
}

/// Change the look as it is now, and keep the rest of it.
pub fn look_change(change: impl FnOnce(&mut serde_json::Value) -> Result<()>) -> Result<()> {
    let _one = look_lock()?;
    let mut look = look()?;
    change(&mut look)?;
    look_write(&look)
}

/// Replace the look with the object in a file, once `allow` has seen which parts only the user
/// sets are changed by it.
pub fn look_set(from: &Path, allow: impl FnOnce(&[&str]) -> Result<()>) -> Result<()> {
    let size = fs::metadata(from)
        .with_context(|| format!("Cannot read {}", from.display()))?
        .len();
    ensure!(size <= LOOK_LIMIT, "A look can be at most 512 KiB");
    let bytes = fs::read(from).with_context(|| format!("Cannot read {}", from.display()))?;
    ensure!(bytes.len() as u64 <= LOOK_LIMIT, "A look can be at most 512 KiB");
    let mut new: serde_json::Value =
        serde_json::from_slice(&bytes).context("A look must be a JSON object")?;
    ensure!(new.is_object(), "A look must be a JSON object");
    crate::look::carry_over(&mut new);
    let _one = look_lock()?;
    // One that cannot be read is what this replaces.
    let was = look().unwrap_or_else(|_| serde_json::json!({}));
    allow(&crate::look::check(&new, &was)?)?;
    look_write(&new)
}

/// Forget the stored look. Returns whether there was one.
pub fn look_reset() -> Result<bool> {
    let _one = look_lock()?;
    match fs::remove_file(look_file()?) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}
