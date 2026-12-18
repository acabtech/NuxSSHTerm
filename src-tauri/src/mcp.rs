//! MCP server (Phase C): `nuxsshterm mcp`.
//!
//! Exposes the automation core as Model Context Protocol tools over stdio
//! (newline-delimited JSON-RPC 2.0), so an LLM agent gets NuxSSHTerm's
//! sessions as first-class tools: list sessions, run a command on one,
//! move files, check/unlock the vault.
//!
//! Protocol: MCP stdio transport — one JSON message per line. Implemented
//! methods: `initialize`, `notifications/initialized` (ignored),
//! `tools/list`, `tools/call`. Unsupported methods get `-32601`.
//!
//! Auth: stdio implies same-user trust, so tools work without a key when
//! `NXSSHTERM_API_KEY` is unset; when it IS set, the key is verified and its
//! scope enforced per tool (`exec`/`sftp` scopes, `vault` for vault tools) —
//! a revoked/expired key disables the surface instead of silently allowing it.

use crate::drive;
use serde_json::{Value, json};
use std::io::{BufRead, Write};

/// Default local target for a remote path: its basename (mirrors CLI `get`).
fn basename_of(p: &str) -> String {
    crate::sftp::base_name(p).to_string()
}

const PROTOCOL_VERSION: &str = "2025-06-18";

pub fn run() -> Result<(), String> {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(response) = handle_line(trimmed) else {
            continue; // notification
        };
        writeln!(out, "{response}").map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Handle one line; `None` = notification (no response).
fn handle_line(line: &str) -> Option<String> {
    let req: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(_) => {
            return Some(error_response(
                Value::Null,
                -32700,
                "parse error: request is not valid JSON",
            ));
        }
    };
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    match (method, id) {
        ("initialize", Some(id)) => Some(json_response(
            id,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "nuxsshterm", "version": env!("CARGO_PKG_VERSION")},
            }),
        )),
        ("initialize", None) => None,
        // Lifecycle notifications and unknown notifications: no response.
        (_, None) => None,
        ("tools/list", Some(id)) => Some(json_response(id, json!({ "tools": tool_descriptors() }))),
        ("tools/call", Some(id)) => Some(json_response(id, call_tool(&req))),
        (other, Some(id)) => Some(error_response(
            id,
            -32601,
            &format!("method not found: {other}"),
        )),
    }
}

fn json_response(id: Value, result: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()
}

fn error_response(id: Value, code: i32, message: &str) -> String {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}).to_string()
}

/// Tool result wrapper: MCP tools return content blocks; structured payloads
/// ride along as pretty JSON text so any client can parse them.
fn tool_text(payload: &Value) -> Value {
    let text = serde_json::to_string_pretty(payload).unwrap_or_else(|_| "{}".into());
    json!({
        "content": [{"type": "text", "text": text}],
        "isError": payload.get("error").is_some(),
    })
}

/// Auth gate: when NXSSHTERM_API_KEY is set it must verify with `scope`;
/// when unset the stdio same-user trust model applies.
fn auth(scope: crate::apikeys::Scope) -> Result<(), String> {
    match std::env::var(drive::API_KEY_ENV) {
        Err(_) => Ok(()),
        Ok(k) => drive::verify_api_key_scoped(&k, scope).map(|_| ()),
    }
}

fn call_tool(req: &Value) -> Value {
    let params = req.get("params").cloned().unwrap_or(json!({}));
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params.get("arguments").cloned().unwrap_or(json!({}));
    let result = run_tool(name, &args);
    match result {
        Ok(v) => tool_text(&v),
        Err(e) => tool_text(&json!({ "error": e })),
    }
}

fn str_arg(args: &Value, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("missing argument: {key}"))
}

fn run_tool(name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "list_sessions" => {
            let tree = crate::store::load_tree();
            let mut flat: Vec<(Vec<String>, crate::model::Node)> = Vec::new();
            crate::model::flatten(&tree, &[], &mut flat);
            let items: Vec<Value> = flat
                .iter()
                .map(|(path, n)| {
                    json!({
                        "path": path.join("/"),
                        "type": n.node_type,
                        "hostname": n.hostname,
                        "port": n.port_or(22),
                        "username": n.username,
                    })
                })
                .collect();
            Ok(json!({ "sessions": items }))
        }
        "get_paths" => Ok(json!({
            "configDir": crate::store::config_dir().display().to_string(),
            "connectionsXml": crate::store::connections_path().display().to_string(),
            "settingsJson": crate::store::settings_path().display().to_string(),
            "vault": crate::vault::vault_path().display().to_string(),
            "log": crate::log::log_path().display().to_string(),
        })),
        "session_exec" => {
            auth(crate::apikeys::Scope::Exec)?;
            let path = str_arg(args, "path")?;
            let command: Vec<String> = args
                .get("command")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .filter(|c: &Vec<String>| !c.is_empty())
                .ok_or("missing argument: command (array of strings)")?;
            let timeout = args
                .get("timeout")
                .and_then(Value::as_u64)
                .unwrap_or(drive::DEFAULT_EXEC_TIMEOUT_SECS);
            let o = drive::exec_remote(&path, &command, timeout, true)?;
            Ok(json!({
                "target": o.target,
                "exit": o.exit,
                "timedOut": o.timed_out,
                "durationMs": o.duration_ms,
                "stdout": o.stdout,
                "stderr": o.stderr,
            }))
        }
        "sftp_ls" => {
            auth(crate::apikeys::Scope::Sftp)?;
            let path = str_arg(args, "path")?;
            let dir = args.get("dir").and_then(Value::as_str).unwrap_or(".");
            let o = drive::sftp_verb(&path, &drive::SftpVerb::Ls { dir: dir.into() }, None)?;
            Ok(json!({ "target": o.target, "entries": o.entries }))
        }
        "sftp_get" => {
            auth(crate::apikeys::Scope::Sftp)?;
            let path = str_arg(args, "path")?;
            let remote = str_arg(args, "remote")?;
            let local = args
                .get("local")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| basename_of(&remote));
            let o = drive::sftp_verb(&path, &drive::SftpVerb::Get { remote, local }, None)?;
            Ok(json!({ "target": o.target, "message": o.message }))
        }
        "sftp_put" => {
            auth(crate::apikeys::Scope::Sftp)?;
            let path = str_arg(args, "path")?;
            let local = str_arg(args, "local")?;
            let remote = args
                .get("remote")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| basename_of(&local));
            let o = drive::sftp_verb(&path, &drive::SftpVerb::Put { local, remote }, None)?;
            Ok(json!({ "target": o.target, "message": o.message }))
        }
        "sftp_rm" | "sftp_mkdir" | "sftp_rmdir" => {
            auth(crate::apikeys::Scope::Sftp)?;
            let path = str_arg(args, "path")?;
            let target = str_arg(args, "target")?;
            let verb = match name {
                "sftp_rm" => drive::SftpVerb::Rm { path: target },
                "sftp_mkdir" => drive::SftpVerb::Mkdir { path: target },
                _ => drive::SftpVerb::Rmdir { path: target },
            };
            let o = drive::sftp_verb(&path, &verb, None)?;
            Ok(json!({ "target": o.target, "message": o.message }))
        }
        "sftp_mv" => {
            auth(crate::apikeys::Scope::Sftp)?;
            let path = str_arg(args, "path")?;
            let from = str_arg(args, "from")?;
            let to = str_arg(args, "to")?;
            let o = drive::sftp_verb(&path, &drive::SftpVerb::Mv { from, to }, None)?;
            Ok(json!({ "target": o.target, "message": o.message }))
        }
        "vault_status" => {
            auth(crate::apikeys::Scope::Vault)?;
            let status = crate::vault::auto_unlock_status();
            Ok(json!({
                "initialized": crate::vault::is_initialized(),
                "autoUnlockConfigured": status.configured,
                "autoUnlockKeyId": status.key_id,
                "autoUnlockKeyRegistered": status.key_registered,
            }))
        }
        "vault_unlock" => {
            auth(crate::apikeys::Scope::Vault)?;
            let handle = crate::vault::headless_unlock()?;
            let id = handle.id().to_string();
            Ok(json!({
                "unlocked": true,
                "keyId": id,
                "note": "credentials verified in memory only; nothing persisted",
            }))
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

/// Tool descriptors: name, description, JSON-schema input contract.
fn tool_descriptors() -> Vec<Value> {
    let s = |name: &str, title: &str, props: Value, required: &[&str]| {
        json!({
            "name": name,
            "description": title,
            "inputSchema": {
                "type": "object",
                "properties": props,
                "required": required,
            },
        })
    };
    vec![
        s(
            "list_sessions",
            "List saved SSH sessions with their stable path identifiers.",
            json!({}),
            &[],
        ),
        s(
            "get_paths",
            "Show configuration file paths for this installation.",
            json!({}),
            &[],
        ),
        s(
            "session_exec",
            "Run one command on a saved SSH session headlessly and capture its output.",
            json!({
                "path": {"type": "string", "description": "Stable session path"},
                "command": {"type": "array", "items": {"type": "string"}, "description": "argv to run remotely"},
                "timeout": {"type": "integer", "description": "Seconds before kill (default 120)"},
            }),
            &["path", "command"],
        ),
        s(
            "sftp_ls",
            "List a remote directory of a saved session.",
            json!({
                "path": {"type": "string"},
                "dir": {"type": "string", "description": "Remote directory (default '.')"},
            }),
            &["path"],
        ),
        s(
            "sftp_get",
            "Download a file from a saved session.",
            json!({
                "path": {"type": "string"},
                "remote": {"type": "string"},
                "local": {"type": "string", "description": "Local target (default: basename)"},
            }),
            &["path", "remote"],
        ),
        s(
            "sftp_put",
            "Upload a file to a saved session.",
            json!({
                "path": {"type": "string"},
                "local": {"type": "string"},
                "remote": {"type": "string", "description": "Remote target (default: basename)"},
            }),
            &["path", "local"],
        ),
        s(
            "sftp_rm",
            "Delete a remote file.",
            json!({
                "path": {"type": "string"},
                "target": {"type": "string"},
            }),
            &["path", "target"],
        ),
        s(
            "sftp_mkdir",
            "Create a remote directory.",
            json!({
                "path": {"type": "string"},
                "target": {"type": "string"},
            }),
            &["path", "target"],
        ),
        s(
            "sftp_rmdir",
            "Remove an empty remote directory.",
            json!({
                "path": {"type": "string"},
                "target": {"type": "string"},
            }),
            &["path", "target"],
        ),
        s(
            "sftp_mv",
            "Rename/move a remote file.",
            json!({
                "path": {"type": "string"},
                "from": {"type": "string"},
                "to": {"type": "string"},
            }),
            &["path", "from", "to"],
        ),
        s(
            "vault_status",
            "Show vault initialization and auto-unlock state (no secrets).",
            json!({}),
            &[],
        ),
        s(
            "vault_unlock",
            "Verify the configured auto-unlock key unwraps the vault (no secrets printed).",
            json!({}),
            &[],
        ),
    ]
}

/* --------------------------------- tests --------------------------------- */

#[cfg(test)]
mod tests {
    use super::*;

    fn line(v: Value) -> String {
        v.to_string()
    }

    #[test]
    fn initialize_handshake() {
        let resp = handle_line(&line(json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-06-18", "capabilities": {}}
        })))
        .unwrap();
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["result"]["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(v["result"]["serverInfo"]["name"], "nuxsshterm");
        assert!(v["result"]["capabilities"]["tools"].is_object());
    }

    #[test]
    fn initialized_notification_is_silent() {
        assert!(
            handle_line(&line(json!({
                "jsonrpc": "2.0", "method": "notifications/initialized"
            })))
            .is_none()
        );
    }

    #[test]
    fn tools_list_has_schemas() {
        let resp = handle_line(&line(json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/list"
        })))
        .unwrap();
        let v: Value = serde_json::from_str(&resp).unwrap();
        let tools = v["result"]["tools"].as_array().unwrap();
        assert!(tools.len() >= 10);
        for t in tools {
            assert!(
                t["inputSchema"].is_object(),
                "tool {} lacks schema",
                t["name"]
            );
            assert!(t["name"].as_str().is_some());
        }
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        assert!(names.contains(&"session_exec"));
        assert!(names.contains(&"sftp_get"));
        assert!(names.contains(&"vault_status"));
    }

    #[test]
    fn unknown_tool_is_tool_error_not_rpc_error() {
        let resp = handle_line(&line(json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "frobnicate", "arguments": {}}
        })))
        .unwrap();
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["result"]["isError"], json!(true));
        assert!(
            v["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("unknown tool")
        );
    }

    #[test]
    fn parse_error_is_rpc_error() {
        let resp = handle_line("garbage").unwrap();
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["error"]["code"], -32700);
    }

    #[test]
    fn unknown_rpc_method_is_rpc_error() {
        let resp = handle_line(&line(json!({
            "jsonrpc": "2.0", "id": 4, "method": "resources/list"
        })))
        .unwrap();
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["error"]["code"], -32601);
    }

    #[test]
    fn session_exec_tool_requires_arguments() {
        let resp = handle_line(&line(json!({
            "jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": {"name": "session_exec", "arguments": {}}
        })))
        .unwrap();
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["result"]["isError"], json!(true));
        let text = v["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("missing argument"), "{text}");
    }
}
