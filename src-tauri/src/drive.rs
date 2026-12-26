//! Agent-driveability core (Phase A).
//!
//! One shared implementation the headless CLI, the control-plane daemon
//! (`serve`, Phase B), and the MCP server (`mcp`, Phase C) all call. Conventions
//! match the CLI: stable `/`-joined session paths as identifiers, secrets are
//! never returned to callers as unstructured text, and every operation carries
//! an explicit timeout so an agent cannot hang on a dead host.
//!
//! Authentication model:
//! - API keys (`nxk1_…`, see `apikeys.rs`) are the credentials of the
//!   automation surface. `verify_api_key` is the single choke point; Phase C
//!   adds scope/expiry checks there.
//! - Vault-backed session passwords are only reachable through the configured
//!   vault auto-unlock source (itself an API key). Without it, sessions run
//!   with agent/key auth only — `-o BatchMode=yes` guarantees fail-fast instead
//!   of an interactive prompt no agent could answer.

use crate::model::{KIND_CONNECTION, Node};
use crate::ssh::LaunchSpec;
use serde::Serialize;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Environment variable carrying the API key for automation callers.
pub const API_KEY_ENV: &str = "NXSSHTERM_API_KEY";

/// Default timeout for `exec` when the caller does not pass one (seconds).
pub const DEFAULT_EXEC_TIMEOUT_SECS: u64 = 120;
/// Default timeout for non-transfer sftp ops (seconds).
pub const DEFAULT_SFTP_TIMEOUT_SECS: u64 = 30;
/// Default timeout for sftp transfers (seconds).
pub const DEFAULT_TRANSFER_TIMEOUT_SECS: u64 = 300;

/* ------------------------------ path lookup ------------------------------ */

/// Resolve a stable session path (`/`-joined, as printed by `nuxsshterm paths`)
/// to its tree node. Fails fast with an agent-friendly error.
pub fn resolve_session(path: &str) -> Result<Node, String> {
    let want: Vec<String> = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if want.is_empty() {
        return Err("empty session path (expected e.g. /group/host)".into());
    }
    let tree = crate::store::load_tree();
    let mut found: Vec<(Vec<String>, Node)> = Vec::new();
    crate::model::flatten(&tree, &[], &mut found);
    found
        .into_iter()
        .find(|(p, _)| *p == want)
        .map(|(_, n)| n)
        .ok_or_else(|| format!("unknown session path: {path}"))
}

/// Backend mirror of the frontend's `specFromNode` — the single conversion
/// used by the GUI PTY flow and the automation surface alike.
pub fn spec_from_node(n: &Node) -> LaunchSpec {
    LaunchSpec {
        host: n.hostname.clone(),
        port: n.port_or(22),
        username: n.username.clone(),
        private_key: n.private_key.clone(),
        x11: !n.x11.is_empty() && !n.x11.to_lowercase().starts_with("don't"),
        forward_agent: n.forward_agent,
        extra_args: n
            .cmdline_args
            .split_whitespace()
            .map(str::to_string)
            .collect(),
        proxy_enabled: n.proxy_enabled,
        proxy_type: n.proxy_type.clone(),
        proxy_host: n.proxy_host.clone(),
        proxy_port: n.proxy_port.clone(),
        proxy_telnet_cmd: n.proxy_telnet_cmd.clone(),
    }
}

/// Guard: the node must be a connectable host.
fn require_connection(node: &Node) -> Result<(), String> {
    if node.node_type != KIND_CONNECTION || node.hostname.trim().is_empty() {
        return Err(format!(
            "'{}' is not a connection node (host is empty or it is a folder)",
            node.name
        ));
    }
    Ok(())
}

/* ------------------------------ vault access ----------------------------- */

/// The saved password for a session, decrypted headlessly through the
/// configured auto-unlock source.
///
/// - Auto-unlock not configured → `Ok(None)`: the caller runs the session with
///   key/agent auth and `BatchMode=yes`, never hanging on a prompt.
/// - Auto-unlock configured but failing → `Err` (a misconfigured unlock must
///   not silently degrade to passwordless auth).
pub fn session_password(path_key: &str) -> Result<Option<String>, String> {
    let handle = match crate::vault::headless_unlock() {
        Ok(h) => h,
        Err(e) if !configured_auto_unlock() => {
            let _ = e; // "not configured" — not an error for the caller
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    handle.password_for(path_key)
}

fn configured_auto_unlock() -> bool {
    crate::vault::auto_unlock_status().configured
}

/* ------------------------------- API keys -------------------------------- */

/// Verify an API key candidate against registered keys (constant-time),
/// honouring expiry, then record the use. Returns the matching record so
/// callers can act on its identity/scopes.
pub fn verify_api_key(candidate: &str) -> Result<crate::store::ApiKeyRecord, String> {
    let key = candidate.trim();
    if key.is_empty() {
        return Err("API key is empty".into());
    }
    let record = crate::store::api_keys()
        .into_iter()
        .find(|r| crate::apikeys::verify(r, key))
        .ok_or_else(|| "API key is not registered (or was revoked)".to_string())?;
    if crate::apikeys::expired(&record) {
        return Err(format!("API key {} is expired", record.id));
    }
    crate::store::api_key_touch(&record.id);
    Ok(record)
}

/// Verify the key and require that it authorises `needed` (Phase C scopes).
pub fn verify_api_key_scoped(
    candidate: &str,
    needed: crate::apikeys::Scope,
) -> Result<crate::store::ApiKeyRecord, String> {
    let record = verify_api_key(candidate)?;
    if !crate::apikeys::authorizes(&record, needed) {
        return Err(format!(
            "API key {} lacks the required scope '{}'",
            record.id,
            needed.as_str()
        ));
    }
    Ok(record)
}

/// Read + verify the API key from `NXSSHTERM_API_KEY`. The gate for privileged
/// automation verbs (`apikeys create|revoke`, Phase B/C control-plane auth).
#[allow(dead_code)] // consumed by the Phase B daemon and Phase C MCP server
pub fn api_key_from_env() -> Result<crate::store::ApiKeyRecord, String> {
    let key = std::env::var(API_KEY_ENV).map_err(|_| {
        format!("{API_KEY_ENV} is not set — an API key is required for this operation")
    })?;
    verify_api_key(&key)
}

/// Read + verify the API key from env and require `needed` scope.
#[allow(dead_code)] // consumed by the Phase B daemon and Phase C MCP server
pub fn api_key_from_env_scoped(
    needed: crate::apikeys::Scope,
) -> Result<crate::store::ApiKeyRecord, String> {
    let key = std::env::var(API_KEY_ENV).map_err(|_| {
        format!("{API_KEY_ENV} is not set — an API key is required for this operation")
    })?;
    verify_api_key_scoped(&key, needed)
}

/// Verify the key from env, or allow bootstrapping when no keys exist at all
/// (otherwise the first key could never be created).
pub fn api_key_from_env_or_bootstrap() -> Result<Option<crate::store::ApiKeyRecord>, String> {
    match std::env::var(API_KEY_ENV) {
        Ok(k) => verify_api_key_scoped(&k, crate::apikeys::Scope::Keys).map(Some),
        Err(_) if crate::store::api_keys().is_empty() => Ok(None),
        Err(_) => Err(format!(
            "{API_KEY_ENV} is not set — creating or revoking keys requires an existing API key once one is registered"
        )),
    }
}

/* -------------------------------- exec ----------------------------------- */

/// Result of a headless `exec` against one session.
#[derive(Debug, Clone, Serialize)]
pub struct ExecOutcome {
    /// `user@host:port` — informational, stable.
    pub target: String,
    /// Remote exit status; `None` when we killed it at the timeout.
    pub exit: Option<i32>,
    /// True when the timeout elapsed and the process was killed.
    pub timed_out: bool,
    /// Wall time of the remote run, milliseconds.
    pub duration_ms: u64,
    /// Captured stdout (only populated in JSON mode; otherwise streamed).
    pub stdout: String,
    /// Captured stderr (only populated in JSON mode; otherwise streamed).
    pub stderr: String,
}

static EXEC_SEQ: AtomicU64 = AtomicU64::new(1);

/// Run one command on a saved session headlessly: `ssh <spec args> <command…>`.
///
/// Reuses the exact auth policy of the GUI terminal (`pty_open`): agent socket
/// export, `IdentitiesOnly` pinning, askpass for the vault-stored password.
/// When no credential is available, `-o BatchMode=yes` makes ssh fail fast
/// instead of waiting on a prompt an agent cannot answer.
pub fn exec_remote(
    path: &str,
    command: &[String],
    timeout_secs: u64,
    capture_output: bool,
) -> Result<ExecOutcome, String> {
    if command.is_empty() {
        return Err("no command given (usage: exec <path> [--timeout N] -- <command…>)".into());
    }
    let node = resolve_session(path)?;
    require_connection(&node)?;
    let path_key: Vec<String> = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let password = session_password(&path_key.join("/"))?;
    let spec = spec_from_node(&node);
    let target = format!(
        "{}@{}:{}",
        if node.username.is_empty() {
            "?"
        } else {
            &node.username
        },
        node.hostname,
        node.port_or(22)
    );
    exec_spec(
        spec,
        password,
        command,
        timeout_secs,
        capture_output,
        target,
    )
}

/// Spec-based exec core, shared by `exec_remote` (store-driven) and the
/// end-to-end localhost test.
pub fn exec_spec(
    spec: LaunchSpec,
    password: Option<String>,
    command: &[String],
    timeout_secs: u64,
    capture_output: bool,
    target: String,
) -> Result<ExecOutcome, String> {
    let auth = crate::store::get_ui_settings().auth;
    let mut effective = spec;
    let mut askpass_password: Option<String> = None;
    if auth.suppresses_credentials() {
        effective.private_key = String::new();
    } else {
        // Treat an empty saved password as absent (matches `has_credential`
        // below): with `Some("")` there is nothing for askpass to supply, so
        // ssh must fall back to BatchMode rather than prompt into a pipe.
        askpass_password = password.filter(|p| !p.is_empty());
    }
    let has_credential = !effective.private_key.is_empty()
        || askpass_password.as_deref().is_some_and(|p| !p.is_empty());
    let (export_agent, identities_only) = auth.session_policy(has_credential);
    let agent_socket = if export_agent {
        crate::agent::session_socket()
    } else {
        None
    };

    // ssh_args() ends with the host; auth options go before it, the command after.
    let mut argv = effective.ssh_args();
    let host = argv.pop().unwrap_or_default();
    if identities_only {
        argv.push("-o".into());
        argv.push("IdentitiesOnly=yes".into());
    }
    if askpass_password.is_none() {
        // No saved password: fail fast rather than prompt into a pipe.
        argv.push("-o".into());
        argv.push("BatchMode=yes".into());
    }
    argv.push(host);
    argv.extend(command.iter().cloned());

    let mut cmd = Command::new("ssh");
    for a in &argv {
        cmd.arg(a);
    }
    if let Some(sock) = agent_socket {
        cmd.env("SSH_AUTH_SOCK", sock);
    }
    let mut _askpass_guard: Option<crate::pty::AskPassFile> = None;
    if let Some(pw) = askpass_password {
        let token = EXEC_SEQ.fetch_add(1, Ordering::Relaxed);
        let (helper, file) = crate::pty::askpass_setup("cli", &pw, token)?;
        cmd.env("SSH_ASKPASS", &helper);
        cmd.env("SSH_ASKPASS_REQUIRE", "force");
        // Any non-empty DISPLAY satisfies ssh's askpass engagement check.
        cmd.env("DISPLAY", ":0");
        cmd.env("NX_PTY_ASKPASS_FILE", &file);
        _askpass_guard = Some(crate::pty::AskPassFile(Some(file)));
    }

    if !capture_output {
        // Stream mode: hand the terminal over, return ssh's status.
        return exec_streaming(cmd, target, timeout_secs);
    }

    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn ssh: {e}"))?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_reader = std::thread::spawn(move || drain_to_string(stdout_pipe));
    let err_reader = std::thread::spawn(move || drain_to_string(stderr_pipe));

    let started = Instant::now();
    let (exit, timed_out) = wait_with_timeout(&mut child, Duration::from_secs(timeout_secs))?;
    let stdout = out_reader.join().unwrap_or_default();
    let stderr = err_reader.join().unwrap_or_default();
    // Give ssh a moment to flush; after a kill the pipes close on their own.
    Ok(ExecOutcome {
        target,
        exit,
        timed_out,
        duration_ms: started.elapsed().as_millis() as u64,
        stdout,
        stderr,
    })
}

/// Stream mode for non-JSON CLI use: inherit stdio, enforce the timeout.
fn exec_streaming(
    mut cmd: Command,
    target: String,
    timeout_secs: u64,
) -> Result<ExecOutcome, String> {
    let started = Instant::now();
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn ssh: {e}"))?;
    let (exit, timed_out) = wait_with_timeout(&mut child, Duration::from_secs(timeout_secs))?;
    Ok(ExecOutcome {
        target,
        exit,
        timed_out,
        duration_ms: started.elapsed().as_millis() as u64,
        stdout: String::new(),
        stderr: String::new(),
    })
}

/// Poll `try_wait` until exit or deadline; on deadline kill and reap.
/// Reuses the PTY layer only where a real terminal is needed; this is plain std.
fn wait_with_timeout(child: &mut Child, timeout: Duration) -> Result<(Option<i32>, bool), String> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            return Ok((status.code(), false));
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Ok((None, true));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Upper bound on captured stdout/stderr per exec. Output beyond this is
/// drained and discarded (so the remote child never blocks on a full pipe)
/// and a truncation marker is appended.
const MAX_EXEC_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

fn drain_to_string<R: std::io::Read + Send + 'static>(pipe: Option<R>) -> String {
    drain_to_string_capped(pipe, MAX_EXEC_OUTPUT_BYTES)
}

fn drain_to_string_capped<R: std::io::Read + Send + 'static>(
    pipe: Option<R>,
    limit: usize,
) -> String {
    let mut buf = Vec::new();
    let mut truncated = false;
    if let Some(mut p) = pipe {
        let mut chunk = [0u8; 8192];
        loop {
            match p.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let room = limit.saturating_sub(buf.len());
                    if room >= n {
                        buf.extend_from_slice(&chunk[..n]);
                    } else {
                        if room > 0 {
                            buf.extend_from_slice(&chunk[..room]);
                        }
                        truncated = true;
                    }
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    }
    let mut s = String::from_utf8_lossy(&buf).into_owned();
    if truncated {
        s.push_str(&format!("\n[output truncated at {limit} bytes]\n"));
    }
    s
}

/* --------------------------------- sftp ---------------------------------- */

/// A requested sftp operation, CLI-parsed.
#[derive(Debug, Clone)]
pub enum SftpVerb {
    Ls { dir: String },
    Get { remote: String, local: String },
    Put { local: String, remote: String },
    Rm { path: String },
    Rmdir { path: String },
    Mkdir { path: String },
    Mv { from: String, to: String },
}

/// Result of one sftp verb.
#[derive(Debug, Clone, Serialize)]
pub struct SftpOutcome {
    pub target: String,
    /// Populated for `ls`.
    pub entries: Option<Vec<crate::sftp::SftpEntry>>,
    /// Populated for transfer/mutation ops: local file written or op confirmation.
    pub message: String,
    pub duration_ms: u64,
}

/// Run one sftp verb against a saved session with a short-lived session:
/// open → op → close, so no session state lingers after the command.
pub fn sftp_verb(
    path: &str,
    verb: &SftpVerb,
    timeout_secs: Option<u64>,
) -> Result<SftpOutcome, String> {
    let node = resolve_session(path)?;
    require_connection(&node)?;
    let path_key: Vec<String> = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let password = session_password(&path_key.join("/"))?;
    let spec = spec_from_node(&node);
    let id = format!("cli-{}", EXEC_SEQ.fetch_add(1, Ordering::Relaxed));
    let (sess, _cwd) = crate::sftp::open(&id, &spec, password)?;
    let started = Instant::now();
    let result = (|| -> Result<SftpOutcome, String> {
        let target = format!(
            "{}@{}:{}",
            if node.username.is_empty() {
                "?"
            } else {
                &node.username
            },
            node.hostname,
            node.port_or(22)
        );
        let timeout = Duration::from_secs(timeout_secs.unwrap_or(match verb {
            SftpVerb::Ls { .. } => DEFAULT_SFTP_TIMEOUT_SECS,
            SftpVerb::Get { .. } | SftpVerb::Put { .. } => DEFAULT_TRANSFER_TIMEOUT_SECS,
            _ => DEFAULT_SFTP_TIMEOUT_SECS,
        }));
        match verb {
            SftpVerb::Ls { dir } => {
                let entries = crate::sftp::list_entries(&sess, dir, timeout)?;
                let count = entries.len();
                Ok(SftpOutcome {
                    target,
                    entries: Some(entries),
                    message: format!("{count} entries"),
                    duration_ms: started.elapsed().as_millis() as u64,
                })
            }
            SftpVerb::Get { remote, local } => {
                let out = crate::sftp::dispatch_op(
                    &sess,
                    &crate::sftp::SftpOp::Get {
                        remote: remote.clone(),
                        local: local.clone(),
                    },
                    timeout,
                )?;
                let msg = if out.err.is_empty() {
                    format!("downloaded {remote} -> {local}")
                } else {
                    out.err.join("; ")
                };
                Ok(SftpOutcome {
                    target,
                    entries: None,
                    message: msg,
                    duration_ms: started.elapsed().as_millis() as u64,
                })
            }
            SftpVerb::Put { local, remote } => {
                if !std::path::Path::new(local).exists() {
                    return Err(format!("local file not found: {local}"));
                }
                let out = crate::sftp::dispatch_op(
                    &sess,
                    &crate::sftp::SftpOp::Put {
                        local: local.clone(),
                        remote: remote.clone(),
                    },
                    timeout,
                )?;
                let msg = if out.err.is_empty() {
                    format!("uploaded {local} -> {remote}")
                } else {
                    out.err.join("; ")
                };
                Ok(SftpOutcome {
                    target,
                    entries: None,
                    message: msg,
                    duration_ms: started.elapsed().as_millis() as u64,
                })
            }
            SftpVerb::Rm { path: p } => {
                crate::sftp::dispatch_op(
                    &sess,
                    &crate::sftp::SftpOp::Rm { path: p.clone() },
                    timeout,
                )?;
                Ok(SftpOutcome {
                    target,
                    entries: None,
                    message: format!("removed {p}"),
                    duration_ms: started.elapsed().as_millis() as u64,
                })
            }
            SftpVerb::Rmdir { path: p } => {
                crate::sftp::dispatch_op(
                    &sess,
                    &crate::sftp::SftpOp::Rmdir { path: p.clone() },
                    timeout,
                )?;
                Ok(SftpOutcome {
                    target,
                    entries: None,
                    message: format!("removed directory {p}"),
                    duration_ms: started.elapsed().as_millis() as u64,
                })
            }
            SftpVerb::Mkdir { path: p } => {
                crate::sftp::dispatch_op(
                    &sess,
                    &crate::sftp::SftpOp::Mkdir { path: p.clone() },
                    timeout,
                )?;
                Ok(SftpOutcome {
                    target,
                    entries: None,
                    message: format!("created {p}"),
                    duration_ms: started.elapsed().as_millis() as u64,
                })
            }
            SftpVerb::Mv { from, to } => {
                crate::sftp::dispatch_op(
                    &sess,
                    &crate::sftp::SftpOp::Rename {
                        from: from.clone(),
                        to: to.clone(),
                    },
                    timeout,
                )?;
                Ok(SftpOutcome {
                    target,
                    entries: None,
                    message: format!("moved {from} -> {to}"),
                    duration_ms: started.elapsed().as_millis() as u64,
                })
            }
        }
    })();
    sess.kill();
    result
}

/* --------------------------------- tests --------------------------------- */

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(hostname: &str) -> Node {
        Node::connection("host", hostname, "user", 22)
    }

    #[test]
    fn resolve_rejects_unknown_paths() {
        let e = resolve_session("/no/such").unwrap_err();
        assert!(e.contains("unknown session path"), "{e}");
        assert!(
            resolve_session("")
                .unwrap_err()
                .contains("empty session path")
        );
    }

    #[test]
    fn require_connection_rejects_folders_and_hostless() {
        let folder = Node::container("g", true);
        let e = require_connection(&folder).unwrap_err();
        assert!(e.contains("not a connection node"));
        let hostless = conn("");
        assert!(require_connection(&hostless).is_err());
        assert!(require_connection(&conn("h.example")).is_ok());
    }

    #[test]
    fn spec_from_node_mirrors_frontend() {
        let mut n = conn("h.example");
        n.username = "root".into();
        n.port = "2222".into();
        n.private_key = "/tmp/id".into();
        n.x11 = "yes".into();
        n.cmdline_args = "-4 -C".into();
        n.proxy_enabled = true;
        n.proxy_type = "SOCKS5".into();
        n.proxy_host = "127.0.0.1".into();
        n.proxy_port = "1080".into();
        n.forward_agent = true;
        let s = spec_from_node(&n);
        assert_eq!(s.host, "h.example");
        assert_eq!(s.port, 2222);
        assert_eq!(s.username, "root");
        assert!(s.x11);
        assert_eq!(s.extra_args, vec!["-4", "-C"]);
        assert!(s.proxy_enabled && s.proxy_type == "SOCKS5");
        assert!(s.forward_agent);
        let args = s.ssh_args();
        assert!(args.contains(&"2222".to_string()) && args.contains(&"h.example".to_string()));
    }

    #[test]
    fn spec_from_node_x11_parity() {
        let mut n = conn("h");
        n.x11 = "Don't".into();
        assert!(!spec_from_node(&n).x11);
        n.x11 = "".into();
        assert!(!spec_from_node(&n).x11);
        n.x11 = "On".into();
        assert!(spec_from_node(&n).x11);
    }

    #[test]
    fn exec_rejects_empty_command() {
        let e = exec_remote("/whatever", &[], 5, true).unwrap_err();
        assert!(e.contains("no command"), "{e}");
    }

    #[test]
    fn verify_api_key_rejects_empty_and_unregistered() {
        assert!(verify_api_key("").is_err());
        assert!(verify_api_key("nxk1_totally_unknown").is_err());
    }

    /// End-to-end proof of the exec core against a real sshd on localhost
    /// (the same throwaway user the sftp driver test uses): askpass password
    /// auth AND key auth, captured output, real exit status. Run explicitly:
    ///   cargo test --manifest-path src-tauri/Cargo.toml -- --ignored
    #[test]
    #[ignore = "requires local nux-sftp-test user + sshd on localhost"]
    fn exec_localhost_end_to_end() {
        use std::process::Command as Cmd;
        if !Cmd::new("id")
            .arg("nux-sftp-test")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            eprintln!("skipping: nux-sftp-test user not present");
            return;
        }
        let spec = LaunchSpec {
            host: "localhost".into(),
            port: 22,
            username: "nux-sftp-test".into(),
            ..Default::default()
        };
        // Askpass password path: real vault-style credential handling.
        let o = exec_spec(
            spec.clone(),
            Some("NuxSftpTest!2026".into()),
            &["echo".into(), "nx-e2e-ok".into()],
            30,
            true,
            "test@localhost:22".into(),
        )
        .expect("password-auth exec");
        assert!(!o.timed_out, "timed out: {:?}", o);
        assert_eq!(o.exit, Some(0), "stderr: {}", o.stderr);
        assert!(o.stdout.contains("nx-e2e-ok"), "stdout: {:?}", o.stdout);

        // Key-auth path with BatchMode (no password available).
        let spec_key = LaunchSpec {
            private_key: "/home/user/.ssh/nux-sftp-test_ed25519".into(),
            ..spec
        };
        let o = exec_spec(
            spec_key,
            None,
            &["whoami".into()],
            30,
            true,
            "test@localhost:22".into(),
        )
        .expect("key-auth exec");
        assert_eq!(o.exit, Some(0), "stderr: {}", o.stderr);
        assert!(o.stdout.contains("nux-sftp-test"), "stdout: {:?}", o.stdout);
    }

    /// Real end-to-end exec on THIS machine: sshd on :22 + the invoking
    /// user's own key auth (BatchMode, no stored password). Skips cleanly
    /// when self-auth isn't configured. Run with -- --ignored.
    #[test]
    #[ignore = "requires sshd on localhost and the invoking user's key auth"]
    fn exec_self_localhost() {
        let user = std::env::var("USER").unwrap_or_else(|_| "sam".into());
        // Probe key-auth self-access first; skip cleanly when unconfigured.
        let probe = Command::new("ssh")
            .args([
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=5",
                "localhost",
                "true",
            ])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !probe {
            eprintln!("skipping: BatchMode self-auth to localhost not available");
            return;
        }
        let spec = LaunchSpec {
            host: "localhost".into(),
            port: 22,
            username: user.clone(),
            ..Default::default()
        };
        let o = exec_spec(
            spec,
            None,
            &["echo".into(), format!("self-e2e-{user}")],
            30,
            true,
            "self@localhost:22".into(),
        )
        .expect("self ssh exec failed — is sshd running with your key authorized?");
        assert_eq!(o.exit, Some(0), "stderr: {}", o.stderr);
        assert!(
            o.stdout.contains(&format!("self-e2e-{user}")),
            "stdout: {:?}",
            o.stdout
        );
        assert!(!o.timed_out);
    }

    #[test]
    fn drain_caps_large_output_but_drains_pipe() {
        let data = vec![b'a'; 100_000];
        let out = drain_to_string_capped(Some(std::io::Cursor::new(data)), 1024);
        assert!(out.starts_with(&"a".repeat(1024)));
        assert!(out.contains("[output truncated at 1024 bytes]"));
        assert!(out.len() < 1100, "len {}", out.len());
        // Under the cap, no marker.
        let small = drain_to_string_capped(Some(std::io::Cursor::new(b"hello".to_vec())), 1024);
        assert_eq!(small, "hello");
    }
}
