//! On-disk persistence: native store is the WinSSHTerm `connections.xml` format itself,
//! which means settings import/export is a straight round-trip. A secondary
//! `settings.json` holds NuxSSHTerm's own non-secret, UI-local settings that must
//! survive restarts but do not belong in the WinSSHTerm schema (agent record,
//! per-session ForwardAgent/favorite flags, UI-local connection fields).

use crate::model::{KIND_CONNECTION, Node};
use crate::xml;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

pub fn config_dir() -> PathBuf {
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("nuxsshterm");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn connections_path() -> PathBuf {
    config_dir().join("connections.xml")
}

pub fn settings_path() -> PathBuf {
    config_dir().join("settings.json")
}

fn default_cursor_style() -> String {
    "block".to_string()
}

fn default_font_family() -> String {
    "\"JetBrains Mono\", ui-monospace, \"DejaVu Sans Mono\", Consolas, monospace".to_string()
}

fn default_bell_style() -> String {
    "visual".to_string()
}

/// Terminal rendering preferences (xterm.js), persisted so they survive restarts.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase", default)]
pub struct TerminalSettings {
    /// xterm.js `fontSize` in CSS pixels.
    pub font_size: u32,
    /// xterm.js `fontFamily` (CSS font-family string; issue #16).
    #[serde(default = "default_font_family")]
    pub font_family: String,
    /// xterm.js `scrollback` (buffer lines kept per pane).
    pub scrollback: u32,
    /// xterm.js `cursorBlink`.
    pub cursor_blink: bool,
    /// xterm.js `cursorStyle` ("block" | "underline" | "bar").
    #[serde(default = "default_cursor_style")]
    pub cursor_style: String,
    /// Bell behavior on terminal BEL: "none" | "visual" | "sound" | "both".
    #[serde(default = "default_bell_style")]
    pub bell_style: String,
}

impl Default for TerminalSettings {
    fn default() -> Self {
        Self {
            font_size: 13,
            font_family: default_font_family(),
            scrollback: 10000,
            cursor_blink: true,
            cursor_style: default_cursor_style(),
            bell_style: default_bell_style(),
        }
    }
}

fn default_true() -> bool {
    true
}

/// SSH authentication ordering (issue #8). Controls whether sessions prefer the
/// credential configured per connection (private key / vault password) or the
/// ssh-agent identities, and whether agent identities are offered as fallback
/// after a credential-first attempt fails.
#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AuthSettings {
    /// "credential_first" | "agent_first" | "agent_only"
    pub auth_order: String,
    /// Offer agent identities as a fallback after the session credential when
    /// "credential_first" is set and a session credential exists.
    /// false = never offer agent identities (credential only).
    pub agent_fallback: bool,
}

impl<'de> Deserialize<'de> for AuthSettings {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Raw {
            #[serde(default)]
            auth_order: String,
            #[serde(default)]
            agent_fallback: Option<bool>,
            /// Legacy timed field (issue #12): `agentFallbackSecs` was only ever
            /// consulted as on/off, so migrate any nonzero value to enabled.
            #[serde(default)]
            agent_fallback_secs: Option<u32>,
        }
        let raw = Raw::deserialize(d)?;
        let agent_fallback = raw
            .agent_fallback
            .or_else(|| raw.agent_fallback_secs.map(|s| s > 0))
            .unwrap_or(true);
        Ok(Self {
            auth_order: raw.auth_order,
            agent_fallback,
        })
    }
}

impl Default for AuthSettings {
    fn default() -> Self {
        Self {
            auth_order: "credential_first".to_string(),
            agent_fallback: true,
        }
    }
}

impl AuthSettings {
    /// Whether stored credentials (private key / vault password) must be
    /// suppressed entirely for this session. True only for `agent_only`,
    /// which promises "only ssh-agent identities (ignore stored credential)".
    pub fn suppresses_credentials(&self) -> bool {
        self.auth_order == "agent_only"
    }

    /// Effective policy for one session: whether to export `SSH_AUTH_SOCK` to
    /// the child and whether to pin identity selection with `IdentitiesOnly`.
    ///
    /// - `agent_only` / `agent_first`: always export the agent socket.
    /// - `credential_first` with a configured credential: export the agent
    ///   socket only when the fallback is enabled — ssh naturally tries the
    ///   explicit `-i` key / askpass password first and agent identities
    ///   after, which realises the staged fallback. With no fallback the
    ///   socket is withheld and `IdentitiesOnly=yes` pins the credential.
    /// - `credential_first` without a credential: nothing to prefer; behave
    ///   like `agent_first` (export the socket if one is configured).
    pub fn session_policy(&self, has_credential: bool) -> (bool, bool) {
        match self.auth_order.as_str() {
            "agent_only" => (true, false),
            "agent_first" => (true, false),
            _ => {
                if has_credential && self.agent_fallback {
                    (true, false)
                } else if has_credential {
                    (false, true)
                } else {
                    (true, false)
                }
            }
        }
    }
}

fn default_auth() -> AuthSettings {
    AuthSettings::default()
}

fn default_vault_auto_lock_minutes() -> u32 {
    0
}

/// "none" | "env" | "file" — where the opt-in auto-unlock API key comes from.
fn default_auto_unlock_source() -> String {
    "none".to_string()
}

/// File transfer preferences for the SFTP commander (v0.5.x modernization).
/// Everything here is non-secret and safe to store in plain `settings.json`.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase", default)]
pub struct TransferSettings {
    /// Prompt before overwriting an existing file/folder in the destination.
    #[serde(default = "default_true")]
    pub confirm_before_overwrite: bool,
    /// Prompt before deleting a file/folder.
    #[serde(default = "default_true")]
    pub confirm_before_delete: bool,
    /// Initial local working directory for the commander; empty falls back to $HOME.
    pub default_local_path: String,
}

impl Default for TransferSettings {
    fn default() -> Self {
        Self {
            confirm_before_overwrite: true,
            confirm_before_delete: true,
            default_local_path: String::new(),
        }
    }
}

/// Connections sidebar layout preferences (v0.5.1): expanded width and
/// collapse behavior.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase", default)]
pub struct SidebarSettings {
    /// Expanded sidebar width in px (drag-resizable), clamped 200–560.
    pub width: u32,
    /// "hover" collapses after `collapse_delay_ms` on pointer-leave; "never"
    /// pins the sidebar open.
    pub collapse_mode: String,
    /// Hover-out collapse delay in ms (0 = collapse immediately).
    pub collapse_delay_ms: u32,
}

impl Default for SidebarSettings {
    fn default() -> Self {
        Self {
            width: 320,
            collapse_mode: "hover".to_string(),
            collapse_delay_ms: 0,
        }
    }
}

fn default_false() -> bool {
    false
}

/// The v0.5.0 modernized UI chrome settings (design-system tweaks + terminal).
/// Everything here is non-secret and safe to store in plain `settings.json`.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase", default)]
pub struct UiSettings {
    /// "comfortable" | "compact" — chrome density.
    pub density: String,
    /// UI font scale multiplier (0.9–1.15).
    pub font_scale: f64,
    /// Show the configuration block under the connections rail.
    pub show_config: bool,
    /// Primary accent color as a CSS hex string (e.g. "#3b82f6").
    pub accent_color: String,
    /// Auto-lock the encrypted vault after this many minutes of inactivity
    /// while unlocked. 0 disables auto-lock.
    #[serde(default = "default_vault_auto_lock_minutes")]
    pub vault_auto_lock_minutes: u32,
    /// Opt-in: unlock the vault on startup with an API key (issue #22).
    #[serde(default)]
    pub vault_auto_unlock_enabled: bool,
    /// Id of the registered API key whose plaintext wraps the vault key.
    #[serde(default)]
    pub vault_auto_unlock_key_id: String,
    /// Where the API key plaintext is read from: "none" | "env" | "file".
    #[serde(default = "default_auto_unlock_source")]
    pub vault_auto_unlock_source: String,
    /// Environment variable name when `source == "env"` (default NUXSSH_API_KEY).
    #[serde(default)]
    pub vault_auto_unlock_env_var: String,
    /// Local file path when `source == "file"`.
    #[serde(default)]
    pub vault_auto_unlock_file_path: String,
    /// Opt-in: publish favorite sessions to Omarchy's "Remote Hosts" menu (issue #23).
    #[serde(default)]
    pub omarchy_menu_integration: bool,
    /// Default for new connections: forward the local ssh-agent to the remote host.
    #[serde(default)]
    pub default_forward_agent: bool,
    /// Default for new connections: private key path (e.g. ~/.ssh/id_ed25519).
    #[serde(default)]
    pub default_private_key: String,
    /// Terminal rendering preferences.
    pub terminal: TerminalSettings,
    /// SFTP commander / file transfer preferences.
    pub transfer: TransferSettings,
    /// Connections sidebar (width / collapse behavior).
    #[serde(default = "default_sidebar")]
    pub sidebar: SidebarSettings,
    /// SSH authentication ordering / agent fallback (issue #8).
    #[serde(default = "default_auth")]
    pub auth: AuthSettings,
    /// Opt-in: restore the last workspace (open tabs + pane layout) on start
    /// (issue #15). Default off for backward-compatible "fresh start".
    #[serde(default = "default_false")]
    pub restore_tabs: bool,
    /// Minimum share (%) a split sibling keeps during gutter drags (issue #18).
    #[serde(default = "default_min_pane_size")]
    pub min_pane_size: u32,
    /// Share (%) a non-maximized pane keeps while another pane is maximized (issue #79).
    #[serde(default = "default_minimized_pane_size")]
    pub minimized_pane_size: u32,
}

fn default_sidebar() -> SidebarSettings {
    SidebarSettings::default()
}

fn default_min_pane_size() -> u32 {
    15
}

fn default_minimized_pane_size() -> u32 {
    5
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            density: "comfortable".to_string(),
            font_scale: 1.0,
            show_config: true,
            accent_color: "#3b82f6".to_string(),
            vault_auto_lock_minutes: default_vault_auto_lock_minutes(),
            vault_auto_unlock_enabled: false,
            vault_auto_unlock_key_id: String::new(),
            vault_auto_unlock_source: default_auto_unlock_source(),
            vault_auto_unlock_env_var: String::new(),
            vault_auto_unlock_file_path: String::new(),
            omarchy_menu_integration: false,
            default_forward_agent: false,
            default_private_key: String::new(),
            terminal: TerminalSettings::default(),
            transfer: TransferSettings::default(),
            sidebar: SidebarSettings::default(),
            auth: AuthSettings::default(),
            restore_tabs: false,
            min_pane_size: default_min_pane_size(),
            minimized_pane_size: default_minimized_pane_size(),
        }
    }
}

/// A stored API key (issue #25): metadata plus the SHA-256 hash of the key
/// plaintext. The plaintext is never persisted — it is shown once when the
/// key is created.
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ApiKeyRecord {
    /// Stable 8-hex id (first 8 chars of the key hash).
    pub id: String,
    /// User-chosen label (unique).
    pub name: String,
    /// Hex SHA-256 of the full key plaintext.
    pub key_hash: String,
    /// ISO-8601 creation timestamp.
    pub created: String,
    /// ISO-8601 of the most recent successful verification; empty until a
    /// consumer uses the key.
    pub last_used: String,
    /// Operation scopes this key may drive. Empty list means the legacy
    /// full-access form ("all"): anything pre-dating scopes keeps working.
    /// Values: `all`, `vault`, `exec`, `sftp`, `keys` (key management).
    #[serde(default)]
    pub scopes: Vec<String>,
    /// Unix epoch seconds after which the key stops verifying; 0 = never.
    #[serde(default)]
    pub expires: u64,
}

fn default_api_keys() -> std::collections::HashMap<String, ApiKeyRecord> {
    std::collections::HashMap::new()
}

/// ISO-8601 UTC timestamp with second precision (used by key records).
pub fn now_iso() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Minimal civil-time conversion (days since epoch → Y-M-D).
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let (h, m, s) = (rem / 3600, rem % 3600 / 60, rem % 60);
    // Days-based civil algorithm (Howard Hinnant's).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mth = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mth <= 2 { y + 1 } else { y };
    format!("{y:04}-{mth:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

/// NuxSSHTerm's own non-secret settings (kept out of the WinSSHTerm XML).
#[derive(Debug, Serialize, Deserialize, Default)]
pub struct Settings {
    /// Serialized last-workspace snapshot (tabs + layout) for issue #15
    /// restore. Never contains vault passwords or secrets.
    #[serde(default)]
    pub workspace: Option<serde_json::Value>,
    /// Socket path of the dedicated `ssh-agent` this app spawned ("" = none).
    #[serde(default)]
    pub agent_socket: String,
    /// PID of that agent, needed by `ssh-agent -k` on stop ("" = unknown).
    #[serde(default)]
    pub agent_pid: String,
    /// UI-local per-session ForwardAgent flags, keyed by the same path key the
    /// vault uses (ancestor names joined by "/").
    #[serde(default)]
    pub forward_agent: HashMap<String, bool>,
    /// UI-local per-session favorite flags (issue #24), same path-key scheme.
    #[serde(default)]
    pub favorites: HashMap<String, bool>,
    /// UI-local connection fields (issue #76): Config-Panel edits that are not
    /// part of the WinSSHTerm XML schema and not covered by the flag maps.
    #[serde(default)]
    pub ui_extras: HashMap<String, UiExtras>,
    /// Modernized UI chrome preferences (v0.5.0).
    #[serde(default)]
    pub ui: UiSettings,
    /// API keys for the CLI/automation surface (issue #25), keyed by id.
    /// Only hashes are stored; plaintext keys are shown once at creation.
    #[serde(default = "default_api_keys")]
    pub api_keys: std::collections::HashMap<String, ApiKeyRecord>,
}

/// UI-local, non-secret connection fields (issue #76): user-editable in the
/// Config Panel and used at launch, but not part of the WinSSHTerm XML schema
/// (model.rs: "UI-local (not persisted to WinSSHTerm XML)"). Persisted in
/// `settings.json` under the same path-key scheme as the flag maps.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq)]
#[serde(default)]
pub struct UiExtras {
    #[serde(default)]
    pub login_dir: String,
    #[serde(default)]
    pub login_cmds: String,
    #[serde(default)]
    pub cmdline_args: String,
    #[serde(default)]
    pub env_color: String,
    #[serde(default)]
    pub custom_id: String,
    #[serde(default)]
    pub custom_type: String,
}

impl UiExtras {
    fn from_node(n: &Node) -> Self {
        Self {
            login_dir: n.login_dir.clone(),
            login_cmds: n.login_cmds.clone(),
            cmdline_args: n.cmdline_args.clone(),
            env_color: n.env_color.clone(),
            custom_id: n.custom_id.clone(),
            custom_type: n.custom_type.clone(),
        }
    }

    fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

pub fn load_settings() -> Settings {
    if let Ok(bytes) = std::fs::read(settings_path())
        && let Ok(s) = serde_json::from_slice::<Settings>(&bytes)
    {
        return s;
    }
    Settings::default()
}

pub fn save_settings(settings: &Settings) -> Result<(), String> {
    let bytes = serde_json::to_vec(settings).map_err(|e| e.to_string())?;
    atomic_write(&settings_path(), &bytes)
}

/// Write `bytes` to `path` via a sibling temp file + `rename` (atomic on the
/// same filesystem). A crash mid-write can then never truncate the existing
/// file; at worst a stale temp file is left behind (issue #37).
pub(crate) fn atomic_write(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .ok_or_else(|| "store path has no parent directory".to_string())?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .ok_or_else(|| "invalid store path".to_string())?;
    let tmp = dir.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));

    let result = (|| -> Result<(), String> {
        let mut f = std::fs::File::create(&tmp)
            .map_err(|e| format!("failed to create {}: {e}", tmp.display()))?;
        f.write_all(bytes)
            .map_err(|e| format!("failed to write {}: {e}", tmp.display()))?;
        f.sync_all()
            .map_err(|e| format!("failed to sync {}: {e}", tmp.display()))?;
        drop(f);
        std::fs::rename(&tmp, path)
            .map_err(|e| format!("failed to replace {}: {e}", path.display()))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// The persisted dedicated-agent record (socket, pid). Empty when unset.
pub fn agent_record() -> (String, String) {
    let s = load_settings();
    (s.agent_socket, s.agent_pid)
}

/// Load the modernized UI chrome settings (v0.5.0).
pub fn get_ui_settings() -> UiSettings {
    load_settings().ui
}

/// Process-wide lock serializing `settings.json` read-modify-write cycles.
/// Tauri runs sync commands concurrently; without this, interleaved
/// load/mutate/save pairs clobber each other's updates (issue #92).
static SETTINGS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn lock_settings() -> std::sync::MutexGuard<'static, ()> {
    // A poisoned lock is still usable: writes are atomic, so recovering the
    // guard after a panic is safe.
    SETTINGS_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Run a read-modify-write cycle on `settings.json` while holding the lock.
/// The closure mutates the loaded settings; the result is persisted atomically
/// before the lock is released.
pub fn with_settings<T>(f: impl FnOnce(&mut Settings) -> T) -> Result<T, String> {
    let _guard = lock_settings();
    let mut s = load_settings();
    let out = f(&mut s);
    save_settings(&s)?;
    Ok(out)
}

/// Persist the modernized UI chrome settings, preserving the other settings.
pub fn set_ui_settings(ui: &UiSettings) -> Result<(), String> {
    with_settings(|s| {
        s.ui = ui.clone();
        // Clamp sanity-sensitive values regardless of what the caller sent.
        s.ui.sidebar.width = s.ui.sidebar.width.clamp(200, 560);
        s.ui.sidebar.collapse_delay_ms = s.ui.sidebar.collapse_delay_ms.min(20_000);
    })
}

/// Load the last saved workspace snapshot, if any (issue #15).
pub fn get_workspace() -> Option<serde_json::Value> {
    load_settings().workspace
}

/// Persist the workspace snapshot (issue #15).
pub fn set_workspace(v: serde_json::Value) -> Result<(), String> {
    with_settings(|s| s.workspace = Some(v))
}

/// Persist the dedicated-agent record (empty strings clear it).
pub fn set_agent_record(socket: &str, pid: &str) {
    let _ = with_settings(|s| {
        s.agent_socket = socket.to_string();
        s.agent_pid = pid.to_string();
    });
}

// API key management helpers (issue #25).
//
// The stored map is keyed by id; helper functions keep the mutation
// + persist logic in one place so both the GUI and the CLI share it.

/// List all stored API keys, sorted by creation time (then name).
pub fn api_keys() -> Vec<ApiKeyRecord> {
    let mut v: Vec<ApiKeyRecord> = load_settings().api_keys.into_values().collect();
    v.sort_by(|a, b| a.created.cmp(&b.created).then_with(|| a.name.cmp(&b.name)));
    v
}

/// True when a key with this label already exists.
pub fn api_key_name_taken(name: &str) -> bool {
    load_settings()
        .api_keys
        .into_values()
        .any(|r| r.name == name)
}

/// Persist a new key record; returns the record (with id/hash, no plaintext).
pub fn api_key_add(record: ApiKeyRecord) -> Result<ApiKeyRecord, String> {
    with_settings(|s| {
        if s.api_keys
            .values()
            .any(|r| r.id == record.id || r.name == record.name)
        {
            return Err("API key id/name conflict".into());
        }
        let id = record.id.clone();
        s.api_keys.insert(id, record.clone());
        Ok(record)
    })
    .and_then(|r| r)
}

/// Revoke the key with this id. True when a key was removed.
pub fn api_key_revoke(id: &str) -> Result<bool, String> {
    with_settings(|s| s.api_keys.remove(id).is_some())
}

/// Record a successful use of the key (best-effort; never fails the call).
pub fn api_key_touch(id: &str) {
    let _ = with_settings(|s| {
        if let Some(r) = s.api_keys.get_mut(id) {
            r.last_used = now_iso();
        }
    });
}

/// Path key for a connection: ancestor names joined by "/" (vault scheme).
fn path_key_of(path: &[String]) -> String {
    path.join("/")
}

/// Collect per-connection ForwardAgent flags into a settings map.
fn collect_forward_agent(nodes: &[Node]) -> HashMap<String, bool> {
    collect_flag(nodes, |n| n.forward_agent)
}

/// Collect per-connection favorite flags into a settings map (issue #24).
fn collect_favorites(nodes: &[Node]) -> HashMap<String, bool> {
    collect_flag(nodes, |n| n.favorite)
}

/// Collect per-connection boolean flags matching `pred` into a path-keyed map.
fn collect_flag(nodes: &[Node], pred: impl Fn(&Node) -> bool) -> HashMap<String, bool> {
    let mut out: HashMap<String, bool> = HashMap::new();
    let mut flat: Vec<(Vec<String>, Node)> = Vec::new();
    let empty: Vec<String> = Vec::new();
    crate::model::flatten(nodes, &empty, &mut flat);
    for (path, n) in flat {
        if n.node_type == KIND_CONNECTION && pred(&n) {
            out.insert(path_key_of(&path), true);
        }
    }
    out
}

/// Apply settings-stored ForwardAgent flags onto a freshly loaded tree.
fn apply_forward_agent(nodes: &mut [Node]) {
    let flags = load_settings().forward_agent;
    apply_forward_agent_flags(nodes, &flags, &mut Vec::new());
}

/// Collect UI-local connection fields (issue #76), keyed by connection path.
/// Only non-default records are stored, matching the sparse flag maps.
fn collect_ui_extras(nodes: &[Node]) -> HashMap<String, UiExtras> {
    let mut out: HashMap<String, UiExtras> = HashMap::new();
    let mut flat: Vec<(Vec<String>, Node)> = Vec::new();
    let empty: Vec<String> = Vec::new();
    crate::model::flatten(nodes, &empty, &mut flat);
    for (path, n) in flat {
        if n.node_type == KIND_CONNECTION {
            let extras = UiExtras::from_node(&n);
            if !extras.is_default() {
                out.insert(path_key_of(&path), extras);
            }
        }
    }
    out
}

/// Apply settings-stored favorite flags onto a freshly loaded tree (issue #24).
fn apply_favorites(nodes: &mut [Node]) {
    let flags = load_settings().favorites;
    apply_favorites_flags(nodes, &flags, &mut Vec::new());
}

/// Apply settings-stored UI-local connection fields onto a freshly loaded tree
/// (issue #76).
fn apply_ui_extras(nodes: &mut [Node]) {
    let extras = load_settings().ui_extras;
    apply_ui_extras_flags(nodes, &extras, &mut Vec::new());
}

/// Walk the real tree in place (no clones) and assign each connection's flag
/// from the persisted map. `flatten` clones nodes, so mutating its output never
/// reached the tree the caller returned.
fn apply_forward_agent_flags(
    nodes: &mut [Node],
    flags: &HashMap<String, bool>,
    prefix: &mut Vec<String>,
) {
    for n in nodes.iter_mut() {
        prefix.push(n.name.clone());
        if n.node_type == KIND_CONNECTION {
            n.forward_agent = flags.get(&path_key_of(prefix)).copied().unwrap_or(false);
        }
        apply_forward_agent_flags(&mut n.children, flags, prefix);
        prefix.pop();
    }
}

/// Same walk as `apply_forward_agent_flags` but for the favorite flag
/// (issue #70: reusing the forward-agent walker corrupted `forward_agent`
/// and never restored `favorite`).
fn apply_favorites_flags(
    nodes: &mut [Node],
    flags: &HashMap<String, bool>,
    prefix: &mut Vec<String>,
) {
    for n in nodes.iter_mut() {
        prefix.push(n.name.clone());
        if n.node_type == KIND_CONNECTION {
            n.favorite = flags.get(&path_key_of(prefix)).copied().unwrap_or(false);
        }
        apply_favorites_flags(&mut n.children, flags, prefix);
        prefix.pop();
    }
}

/// Same walk for the UI-local connection fields (issue #76). Only overrides
/// when a record exists, so untouched connections keep their parsed values.
fn apply_ui_extras_flags(
    nodes: &mut [Node],
    extras: &HashMap<String, UiExtras>,
    prefix: &mut Vec<String>,
) {
    for n in nodes.iter_mut() {
        prefix.push(n.name.clone());
        if n.node_type == KIND_CONNECTION
            && let Some(e) = extras.get(&path_key_of(prefix))
        {
            n.login_dir = e.login_dir.clone();
            n.login_cmds = e.login_cmds.clone();
            n.cmdline_args = e.cmdline_args.clone();
            n.env_color = e.env_color.clone();
            n.custom_id = e.custom_id.clone();
            n.custom_type = e.custom_type.clone();
        }
        apply_ui_extras_flags(&mut n.children, extras, prefix);
        prefix.pop();
    }
}

/// Load the session tree; returns an empty tree on first run.
pub fn load_tree() -> Vec<Node> {
    let mut nodes = if let Ok(s) = std::fs::read_to_string(connections_path())
        && let Ok(nodes) = xml::parse_connections(&s)
    {
        nodes
    } else {
        Vec::new()
    };
    apply_forward_agent(&mut nodes);
    apply_favorites(&mut nodes);
    apply_ui_extras(&mut nodes);
    nodes
}

pub fn save_tree(nodes: &[Node]) -> Result<(), String> {
    // Never persist plaintext passwords — strip them before writing to disk.
    // The write is atomic: load_tree() silently degrades to an empty tree on a
    // parse failure, so a torn connections.xml would be overwritten with that
    // empty tree on the next save and lose every session permanently (#37).
    let xml = export_xml(nodes);
    atomic_write(&connections_path(), xml.as_bytes())?;
    // Persist UI-local ForwardAgent/favorite flags and connection fields in
    // settings.json (not the WinSSHTerm XML). Failures are non-fatal, as before.
    let _ = with_settings(|s| {
        s.forward_agent = collect_forward_agent(nodes);
        s.favorites = collect_favorites(nodes);
        s.ui_extras = collect_ui_extras(nodes);
    });
    Ok(())
}

/// Serialise a tree for saving/export with every password removed.
///
/// Vault passwords must never leave the encrypted vault: both `save_tree` and
/// the user-facing export use this function.
pub fn export_xml(nodes: &[Node]) -> String {
    let mut clean = nodes.to_vec();
    crate::model::strip_passwords(&mut clean);
    xml::write_connections(&clean)
}

/// Import a WinSSHTerm `connections.xml` / `.settings` file into the native store.
pub fn import_connections_xml(xml_text: &str) -> Result<Vec<Node>, String> {
    let nodes = xml::parse_connections(xml_text)?;
    if nodes.is_empty() {
        return Err("no sessions found in file".into());
    }
    Ok(nodes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_replaces_existing_content() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);

        let path = std::env::temp_dir().join(format!(
            "nx-atomic-write-test-{}-{}.tmp",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&path);

        atomic_write(&path, b"old").unwrap();
        atomic_write(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");

        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn export_xml_never_contains_passwords() {
        let mut node = Node::connection("Prod", "prod.example", "deploy", 22);
        node.password = "super-secret".into();
        let tree = vec![node];

        let exported = export_xml(&tree);

        assert!(exported.contains("prod.example"));
        assert!(exported.contains("deploy"));
        assert!(
            !exported.contains("super-secret"),
            "export must strip passwords"
        );
        assert!(
            exported.contains("Password=\"\""),
            "password attribute must be blank in exports"
        );
    }

    #[test]
    fn forward_agent_flags_apply_to_real_tree() {
        let mut nodes = vec![
            Node::container("group", true).with_children(vec![Node::connection(
                "nested",
                "nested.example",
                "u",
                22,
            )]),
            Node::connection("top", "top.example", "u", 22),
        ];
        let mut flags = HashMap::new();
        flags.insert("group/nested".to_string(), true);
        flags.insert("top".to_string(), true);

        apply_forward_agent_flags(&mut nodes, &flags, &mut Vec::new());

        assert!(
            nodes[0].children[0].forward_agent,
            "nested flag must reach the returned tree"
        );
        assert!(
            nodes[1].forward_agent,
            "top-level flag must reach the returned tree"
        );
    }

    #[test]
    fn forward_agent_flags_default_to_false() {
        let mut nodes = vec![Node::connection("top", "top.example", "u", 22)];
        nodes[0].forward_agent = true;

        apply_forward_agent_flags(&mut nodes, &HashMap::new(), &mut Vec::new());

        assert!(!nodes[0].forward_agent);
    }

    #[test]
    fn favorite_flags_apply_to_real_tree() {
        let mut nodes = vec![
            Node::container("group", true).with_children(vec![Node::connection(
                "nested",
                "nested.example",
                "u",
                22,
            )]),
            Node::connection("top", "top.example", "u", 22),
        ];
        let mut flags = HashMap::new();
        flags.insert("group/nested".to_string(), true);
        flags.insert("top".to_string(), true);

        apply_favorites_flags(&mut nodes, &flags, &mut Vec::new());

        assert!(
            nodes[0].children[0].favorite,
            "nested favorite must reach the returned tree"
        );
        assert!(nodes[1].favorite);
    }

    #[test]
    fn favorite_flags_never_touch_forward_agent() {
        // Issue #70: apply_favorites reused the forward-agent walker, so every
        // load_tree() wrote favorite booleans into forward_agent and left
        // favorite unrestored.
        let mut nodes = vec![Node::connection("top", "top.example", "u", 22)];
        nodes[0].forward_agent = true;
        let mut flags = HashMap::new();
        flags.insert("top".to_string(), true);

        apply_favorites_flags(&mut nodes, &flags, &mut Vec::new());

        assert!(nodes[0].favorite);
        assert!(
            nodes[0].forward_agent,
            "favorites pass must not corrupt forward_agent"
        );
    }

    #[test]
    fn collect_and_apply_ui_extras_round_trip() {
        let mut nodes = vec![
            Node::container("group", true).with_children(vec![Node::connection(
                "nested",
                "nested.example",
                "u",
                22,
            )]),
            Node::connection("plain", "plain.example", "u", 22),
        ];
        nodes[0].children[0].login_dir = "/var/www".into();
        nodes[0].children[0].login_cmds = "cd /srv".into();
        nodes[0].children[0].cmdline_args = "-vvv".into();
        nodes[0].children[0].env_color = "#00ff00".into();
        nodes[0].children[0].custom_id = "id-42".into();
        nodes[0].children[0].custom_type = "prod".into();

        let extras = collect_ui_extras(&nodes);

        assert_eq!(extras.len(), 1, "default-only connections must not be stored");
        assert!(extras.contains_key("group/nested"));

        // Fresh tree as it comes back from a parse: all six fields empty.
        let mut loaded = vec![Node::container("group", true).with_children(vec![Node::connection(
            "nested",
            "nested.example",
            "u",
            22,
        )])];
        apply_ui_extras_flags(&mut loaded, &extras, &mut Vec::new());
        let n = &loaded[0].children[0];
        assert_eq!(n.login_dir, "/var/www");
        assert_eq!(n.login_cmds, "cd /srv");
        assert_eq!(n.cmdline_args, "-vvv");
        assert_eq!(n.env_color, "#00ff00");
        assert_eq!(n.custom_id, "id-42");
        assert_eq!(n.custom_type, "prod");
    }

    #[test]
    fn ui_extras_missing_record_keeps_existing_values() {
        let mut nodes = vec![Node::connection("top", "top.example", "u", 22)];
        nodes[0].login_dir = "/keep".into();

        apply_ui_extras_flags(&mut nodes, &HashMap::new(), &mut Vec::new());

        assert_eq!(nodes[0].login_dir, "/keep");
    }

    #[test]
    fn collect_and_apply_use_the_same_path_key() {
        let mut nodes = vec![
            Node::container("group", true).with_children(vec![Node::connection(
                "nested",
                "nested.example",
                "u",
                22,
            )]),
        ];
        nodes[0].children[0].forward_agent = true;
        let flags = collect_forward_agent(&nodes);

        assert_eq!(flags.get("group/nested"), Some(&true));

        let mut loaded = vec![
            Node::container("group", true).with_children(vec![Node::connection(
                "nested",
                "nested.example",
                "u",
                22,
            )]),
        ];
        apply_forward_agent_flags(&mut loaded, &flags, &mut Vec::new());
        assert!(loaded[0].children[0].forward_agent);
    }

    #[test]
    fn agent_only_suppresses_credentials() {
        let auth = AuthSettings {
            auth_order: "agent_only".into(),
            agent_fallback: true,
        };
        assert!(auth.suppresses_credentials());
    }

    #[test]
    fn credential_fallback_bool_matches_legacy_secs_semantics() {
        // Issue #12: the runtime only ever treated the timed fallback as on/off.
        let on: AuthSettings =
            serde_json::from_str(r#"{"authOrder":"credential_first","agentFallbackSecs":5}"#)
                .unwrap();
        assert!(on.agent_fallback);
        assert_eq!(on.session_policy(true), (true, false));

        let off: AuthSettings =
            serde_json::from_str(r#"{"authOrder":"credential_first","agentFallbackSecs":0}"#)
                .unwrap();
        assert!(!off.agent_fallback);
        assert_eq!(off.session_policy(true), (false, true));
    }
}
