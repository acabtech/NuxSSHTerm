//! NuxSSHTerm — Tauri backend.

mod agent;
mod apikeys;
mod cli;
mod daemon;
mod drive;
mod importcmd;
mod kdbx;
mod local_fs;
mod log;
mod mcp;
mod model;
mod omarchy;
mod pty;
mod putty;
mod sftp;
mod ssh;
mod store;
mod vault;
mod wsst_crypto;
mod xml;

use model::Node;
use store::UiSettings;

#[tauri::command]
fn load_tree() -> Vec<Node> {
    store::load_tree()
}

/// Return the persisted modernized-UI chrome settings (v0.5.0).
#[tauri::command]
fn get_ui_settings() -> UiSettings {
    store::get_ui_settings()
}

/// Persist the modernized-UI chrome settings.
#[tauri::command]
fn set_ui_settings(ui: UiSettings) -> Result<(), String> {
    store::set_ui_settings(&ui)?;
    // Omarchy favorites are opt-in; switching the setting publishes or removes
    // the managed rows immediately (issue #23). Non-Omarchy hosts are a no-op.
    omarchy::sync_for_settings(&ui).inspect_err(|e| log::error("omarchy_sync", e))?;
    Ok(())
}

/// Load the last saved workspace snapshot (issue #15), if any.
#[tauri::command]
fn get_workspace() -> Option<serde_json::Value> {
    store::get_workspace()
}

/// Persist the workspace snapshot (issue #15).
#[tauri::command]
fn set_workspace(v: serde_json::Value) -> Result<(), String> {
    store::set_workspace(v)
}

#[tauri::command]
fn save_tree(tree: Vec<Node>) -> Result<(), String> {
    store::save_tree(&tree).inspect_err(|e| {
        log::error("save_tree", e);
    })?;
    if store::get_ui_settings().omarchy_menu_integration {
        omarchy::sync(&tree).inspect_err(|e| log::error("omarchy_sync", e))?;
    }
    Ok(())
}

#[tauri::command]
fn config_dir() -> String {
    store::config_dir().to_string_lossy().to_string()
}

#[tauri::command]
fn omarchy_status() -> omarchy::OmarchyStatus {
    omarchy::status()
}

#[tauri::command]
fn omarchy_sync() -> Result<usize, String> {
    omarchy::sync(&store::load_tree())
}

#[tauri::command]
fn take_pending_session() -> Option<String> {
    omarchy::take_pending_session()
}

/// Generate a new API key (issue #25). Returns the plaintext key — shown to
/// the user exactly once — plus the stored (hash-only) record.
#[tauri::command]
fn api_key_create(name: String) -> Result<(String, store::ApiKeyRecord), String> {
    let key = apikeys::generate(&name)?; // GUI keys: full access, no expiry
    let record = store::api_key_add(key.record)?;
    log::info("api_key_create", &format!("created API key {}", record.id));
    Ok((key.plaintext, record))
}

/// List stored API keys (hashes included for id display; never the plaintext).
#[tauri::command]
fn api_key_list() -> Vec<store::ApiKeyRecord> {
    store::api_keys()
}

/// Revoke an API key by id. If it was the auto-unlock key, its wrapped vault
/// key is discarded too (issue #22).
#[tauri::command]
fn api_key_revoke(id: String) -> Result<bool, String> {
    let removed = store::api_key_revoke(&id).inspect(|_| {
        log::info("api_key_revoke", &format!("revoked API key {id}"));
    })?;
    if removed {
        vault::on_api_key_revoked(&id);
    }
    Ok(removed)
}

/// Parse a WinSSHTerm `connections.xml` / exported `.settings` file for preview/import.
#[tauri::command]
fn import_connections_file(path: String) -> Result<Vec<Node>, String> {
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {path}: {e}"))
        .inspect_err(|e| {
            log::error("import_connections_file", e);
        })?;
    store::import_connections_xml(&text).inspect_err(|e| {
        log::error("import_connections_file", e);
    })
}

/// Write the current tree back out in WinSSHTerm format (round-trip export).
#[tauri::command]
fn export_connections_file(path: String, tree: Vec<Node>) -> Result<(), String> {
    // Never write plaintext passwords to an exported file either.
    std::fs::write(&path, store::export_xml(&tree))
        .map_err(|e| e.to_string())
        .inspect_err(|e| {
            log::error("export_connections_file", e);
        })
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Headless CLI mode (issues #27/#26): recognized subcommands run
    // non-interactively and exit; anything else starts the GUI as before.
    let args: Vec<String> = std::env::args().skip(1).collect();
    let exit_code = match cli::parse(&args) {
        cli::ParseResult::Cli(inv) => Some(cli::execute(&inv)),
        cli::ParseResult::UsageError { message, json } => {
            cli::print_error(json, &message);
            Some(cli::EXIT_USAGE)
        }
        cli::ParseResult::Gui { session } => {
            if let Some(path_key) = session
                && let Err(e) = omarchy::set_pending_session(&path_key)
            {
                eprintln!("warning: cannot queue session launch: {e}");
            }
            None
        }
    };
    if let Some(code) = exit_code {
        std::process::exit(code);
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .manage(pty::PtyState::default())
        .manage(vault::VaultState::default())
        .manage(sftp::SftpState::default())
        .manage(agent::AgentState::default())
        .invoke_handler(tauri::generate_handler![
            load_tree,
            save_tree,
            config_dir,
            get_ui_settings,
            set_ui_settings,
            omarchy_status,
            omarchy_sync,
            take_pending_session,
            get_workspace,
            set_workspace,
            import_connections_file,
            export_connections_file,
            pty::pty_open,
            pty::pty_write,
            pty::pty_resize,
            pty::pty_close,
            pty::pty_alive,
            vault::vault_status,
            vault::vault_init,
            vault::vault_unlock,
            vault::vault_auto_unlock_enable,
            vault::vault_auto_unlock_disable,
            vault::vault_auto_unlock_status,
            vault::vault_unlock_auto,
            vault::vault_lock,
            vault::vault_reset,
            vault::vault_get_passwords,
            vault::vault_put_password,
            vault::vault_remove_password,
            vault::vault_get_ppk_map,
            vault::vault_put_ppk_import,
            importcmd::import_sessions_file,
            importcmd::puttygen_available,
            importcmd::convert_ppk,
            kdbx::keepassxc_available,
            sftp::sftp_open,
            sftp::sftp_close,
            sftp::sftp_list,
            sftp::sftp_op,
            local_fs::home_dir,
            local_fs::local_list,
            local_fs::local_mkdir,
            local_fs::local_rmdir,
            local_fs::local_rm,
            local_fs::local_rename,
            local_fs::local_remove,
            agent::agent_status,
            agent::agent_start,
            agent::agent_stop,
            agent::agent_add,
            agent::agent_remove,
            agent::agent_remove_all,
            api_key_create,
            api_key_list,
            api_key_revoke,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
