//! Which vault to use and where its index lives, from `~/.amber/config.json`:
//!
//!   { "vault": "C:\\Notes", "vaults": { "C:\\Notes": { "read_only": ["Shared"] } } }
//!
//! Only "vault" is needed. Optional, per vault:
//!   read_only     top folders holding copies; when a note exists twice, the other one is preferred
//!   index         where to keep the index (default: ~/.amber/index-<id>.db)
//!   mirror        a local copy of a vault on a slow or online drive, to read instead of it
//!   sync_command  program and arguments that refresh the mirror; sync_state is the JSON file
//!                 in which it records "last_sync" (seconds), so it is not started too often
//!
//! Environment variables override the file: AMBER_CONFIG, AMBER_VAULT, AMBER_MIRROR, AMBER_DB.
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Clone, Default)]
pub struct Config {
    pub vault: PathBuf,
    pub mirror: PathBuf,
    pub db: PathBuf,
    pub sync_state: PathBuf,
    pub sync_command: Vec<String>,
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_default()
}

fn settings_file() -> PathBuf {
    std::env::var_os("AMBER_CONFIG").map(PathBuf::from).unwrap_or_else(|| home().join(".amber").join("config.json"))
}

fn settings() -> Value {
    let text = std::fs::read_to_string(settings_file()).unwrap_or_default();
    serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap_or(json!({}))
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_str()).map(String::from).collect()
}

impl Config {
    pub fn load() -> Config {
        let all = settings();
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let vault = env("AMBER_VAULT").or_else(|| all["vault"].as_str().map(String::from)).unwrap_or_default();
        let own = &all["vaults"][vault.as_str()];
        let text = |k: &str| own[k].as_str().map(String::from);
        let mirror = env("AMBER_MIRROR").or_else(|| text("mirror")).unwrap_or_else(|| vault.clone());
        let db = env("AMBER_DB").or_else(|| text("index")).map(PathBuf::from).unwrap_or_else(|| {
            let id = sha1_smol::Sha1::from(vault.to_lowercase().as_bytes()).digest().to_string();
            settings_file().with_file_name(format!("index-{}.db", &id[..10]))
        });
        Config {
            vault: vault.into(),
            mirror: mirror.into(),
            db,
            sync_state: text("sync_state").unwrap_or_default().into(),
            sync_command: if env("AMBER_MIRROR").is_some() { vec![] } else { strings(&own["sync_command"]) },
        }
    }

    /// Has a vault been chosen yet?
    pub fn configured(&self) -> bool {
        !self.mirror.as_os_str().is_empty()
    }

    /// The vault folder's own name, for the window.
    pub fn name(&self) -> String {
        self.vault.file_name().unwrap_or(self.vault.as_os_str()).to_string_lossy().into_owned()
    }

    /// Full path for a vault-relative path with forward slashes.
    pub fn vault_path(&self, rel: &str) -> String {
        self.vault.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR)).to_string_lossy().into_owned()
    }
}

/// Make `folder` the vault that Amber opens from now on. Other settings are kept.
pub fn choose_vault(folder: &Path) -> Result<(), String> {
    if !folder.is_dir() {
        return Err(format!("{} is not a folder", folder.display()));
    }
    let folder = std::path::absolute(folder).map_err(|e| e.to_string())?;
    let file = settings_file();
    let mut all = settings();
    if !all.is_object() {
        all = json!({});
    }
    all["vault"] = json!(folder.to_string_lossy());
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(&all).map_err(|e| e.to_string())?;
    std::fs::write(&file, text).map_err(|e| format!("cannot write {}: {e}", file.display()))
}

/// Top folders that hold copies of other notes (see `read_only` above).
pub fn read_only() -> &'static [String] {
    static TOP: OnceLock<Vec<String>> = OnceLock::new();
    TOP.get_or_init(|| {
        let all = settings();
        let vault = std::env::var("AMBER_VAULT").ok().or_else(|| all["vault"].as_str().map(String::from)).unwrap_or_default();
        strings(&all["vaults"][vault.as_str()]["read_only"])
    })
}

pub const SYNC_EVERY_SECS: f64 = 20.0 * 60.0;
pub const SUMMARY_CHARS: usize = 600;

pub fn is_read_only(rel: &str) -> bool {
    let top = rel.split('/').next().unwrap_or("");
    read_only().iter().any(|t| t == top)
}
