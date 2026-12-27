//! Control-plane daemon (Phase B): `nuxsshterm serve`.
//!
//! A Unix-socket JSON-RPC 2.0 server that lets an external agent drive the
//! client persistently — the piece the fire-and-exit CLI cannot be:
//!
//! - **Persistent vault unlock:** one `vault.unlock` recovers the vault key
//!   once and it stays in daemon memory (zeroized on `vault.lock` or exit);
//!   every later session gets vault passwords without re-verifying.
//! - **Long-lived sessions:** `session.open` spawns a piped (non-TTY) ssh
//!   shell; `session.exec` runs a command inside it and waits for a completion
//!   marker, returning captured output and exit status.
//! - **Event feed:** an in-memory ring buffer of daemon events
//!   (`events.list {since}`) so an agent can observe what happened.
//!
//! Protocol: newline-delimited JSON-RPC 2.0. Every request except `ping`
//! must carry `params.token` — an API key verified per request against the
//! registered keys (scopes enforced, last-use recorded). The socket file is
//! created 0600 in the config dir.

use crate::drive;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Default socket path: `<config>/daemon.sock`.
pub fn default_socket_path() -> std::path::PathBuf {
    crate::store::config_dir().join("daemon.sock")
}

/// One daemon event (ring-buffered, monotonically numbered).
#[derive(Clone, serde::Serialize)]
pub struct Event {
    pub seq: u64,
    pub ts: String,
    pub kind: String,
    pub detail: String,
}

/// Bounds on a persistent session's buffered stdout/stderr (issue #121).
const MAX_SESSION_LINES: usize = 2000;
const MAX_SESSION_BYTES: usize = 1024 * 1024;
const MAX_SESSION_LINE_BYTES: usize = 64 * 1024;
const TRUNCATION_MARKER: &str = "[earlier output truncated]";

/// A bounded FIFO of output lines. Oldest lines are dropped once the line or
/// byte cap is exceeded, and `dropped` records that truncation happened.
/// Absolute sequence numbers (`base + index`) let an in-flight exec find its
/// completion marker even after older lines have been evicted.
#[derive(Default)]
struct SessionBuffer {
    lines: Vec<String>,
    bytes: usize,
    base: u64,
    dropped: bool,
}

impl SessionBuffer {
    fn push(&mut self, mut line: String) {
        if line.len() > MAX_SESSION_LINE_BYTES {
            let mut cut = MAX_SESSION_LINE_BYTES;
            while cut > 0 && !line.is_char_boundary(cut) {
                cut -= 1;
            }
            line.truncate(cut);
            line.push_str(" …[line truncated]");
        }
        self.bytes = self.bytes.saturating_add(line.len() + 1);
        self.lines.push(line);
        while self.lines.len() > MAX_SESSION_LINES
            || (self.bytes > MAX_SESSION_BYTES && self.lines.len() > 1)
        {
            let removed = self.lines.remove(0);
            self.bytes = self.bytes.saturating_sub(removed.len() + 1);
            self.base += 1;
            self.dropped = true;
        }
    }

    fn end_seq(&self) -> u64 {
        self.base + self.lines.len() as u64
    }

    fn find_marker(&self, start: u64, marker: &str) -> Option<(usize, String)> {
        self.lines
            .iter()
            .enumerate()
            .find(|(i, l)| self.base + *i as u64 >= start && l.starts_with(marker))
            .map(|(i, l)| (i, l.clone()))
    }

    fn lines_between(&self, start: u64, end_excl: u64) -> Vec<String> {
        self.lines
            .iter()
            .enumerate()
            .filter(|(i, _)| {
                let seq = self.base + *i as u64;
                seq >= start && seq < end_excl
            })
            .map(|(_, l)| l.clone())
            .collect()
    }

    fn take_through(&mut self, idx: usize) {
        let n = idx + 1;
        for removed in self.lines.drain(..n) {
            self.bytes = self.bytes.saturating_sub(removed.len() + 1);
        }
        self.base += n as u64;
    }

    /// Drain everything; returns the lines and whether anything was dropped.
    fn take_all(&mut self) -> (Vec<String>, bool) {
        let lines = std::mem::take(&mut self.lines);
        self.bytes = 0;
        self.base += lines.len() as u64;
        let dropped = self.dropped;
        self.dropped = false;
        (lines, dropped)
    }
}

fn read_session_lines<R: BufRead>(
    mut reader: R,
    buf: Arc<Mutex<SessionBuffer>>,
    progress: Option<Arc<Condvar>>,
) {
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                while line.ends_with('\n') || line.ends_with('\r') {
                    line.pop();
                }
                buf.lock().unwrap().push(line);
                if let Some(p) = &progress {
                    p.notify_all();
                }
            }
        }
    }
}

/// A long-lived piped ssh shell managed by the daemon.
struct DaemonSession {
    path_key: String,
    target: String,
    stdin: Mutex<std::process::ChildStdin>,
    /// Lines seen on stdout (banner, command output, markers), bounded.
    out: Arc<Mutex<SessionBuffer>>,
    err: Arc<Mutex<SessionBuffer>>,
    /// Signalled by the reader thread whenever new stdout arrives.
    progress: Arc<Condvar>,
    dead: AtomicBool,
    /// The ssh child, kept so exits can be detected/reaped (a watcher
    /// thread sets `dead`) and so `session.close` can kill it. `None`
    /// once the child has been reaped.
    child: Mutex<Option<std::process::Child>>,
    /// SSH_ASKPASS secret file kept alive for the lifetime of the session:
    /// ssh performs auth asynchronously, so the file must outlive
    /// `session_open` (it is deleted when the session is dropped).
    /// `None` when the session used key/agent auth.
    askpass_file: Mutex<Option<crate::pty::AskPassFile>>,
}

struct DaemonInner {
    vault: Mutex<Option<crate::vault::VaultKeyHandle>>,
    sessions: Mutex<HashMap<String, Arc<DaemonSession>>>,
    events: Mutex<VecDeque<Event>>,
    seq: AtomicU64,
}

impl DaemonInner {
    fn emit(&self, kind: &str, detail: String) {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst);
        let mut events = self.events.lock().unwrap();
        if events.len() >= 1000 {
            events.pop_front();
        }
        events.push_back(Event {
            seq,
            ts: crate::store::now_iso(),
            kind: kind.to_string(),
            detail,
        });
    }
}

/// Start serving on `socket_path`. Blocks until the listener is closed
/// (`kill`/`Ctrl-C`); returns the joinable accept loop's end state.
pub fn serve(socket_path: &std::path::Path) -> Result<(), String> {
    if crate::store::api_keys().is_empty() {
        return Err(
            "no API keys registered — create one first: nuxsshterm apikeys create <name>".into(),
        );
    }
    // Remove a stale socket from a previous unclean shutdown.
    let _ = std::fs::remove_file(socket_path);
    let listener = UnixListener::bind(socket_path)
        .map_err(|e| format!("cannot bind {}: {e}", socket_path.display()))?;
    // Only the invoking user may talk to the control plane.
    let _ = std::fs::set_permissions(
        socket_path,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    );

    let inner = Arc::new(DaemonInner {
        vault: Mutex::new(None),
        sessions: Mutex::new(HashMap::new()),
        events: Mutex::new(VecDeque::new()),
        seq: AtomicU64::new(1),
    });
    inner.emit(
        "daemon.start",
        format!("listening on {}", socket_path.display()),
    );
    eprintln!("nuxsshterm daemon listening on {}", socket_path.display());

    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let inner = Arc::clone(&inner);
                std::thread::spawn(move || {
                    let _ = handle_connection(stream, &inner);
                });
            }
            Err(e) => crate::log::error("daemon.accept", &e.to_string()),
        }
    }
    Ok(())
}

fn handle_connection(stream: UnixStream, inner: &Arc<DaemonInner>) -> Result<(), String> {
    let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
            return Ok(()); // client hung up
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let response = handle_line(trimmed, inner);
        let mut stream = stream.try_clone().map_err(|e| e.to_string())?;
        writeln!(stream, "{response}").map_err(|e| e.to_string())?;
    }
}

/// Handle one JSON-RPC line; always returns a serializable response unless
/// the request was a notification (no `id`).
fn handle_line(line: &str, inner: &Arc<DaemonInner>) -> String {
    let req: Result<Value, _> = serde_json::from_str(line);
    let Ok(req) = req else {
        return json_response(
            Value::Null,
            Err(json_error(
                -32700,
                "parse error",
                "request is not valid JSON".into(),
            )),
        );
    };
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    if id.is_null() {
        // Notification: nothing meaningful to run; ignore silently.
        return String::new();
    }
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or(json!({}));
    let outcome = dispatch(method, &params, inner);
    let _ = id;
    json_response(id, outcome)
}

fn json_response(id: Value, result: Result<Value, Value>) -> String {
    match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string(),
        Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}).to_string(),
    }
}

fn json_error(code: i32, message: &str, data: Value) -> Value {
    json!({"code": code, "message": message, "data": data})
}

/// Method table. Auth: every method except `ping` requires a token whose
/// scope covers the operation; verification also records last-use.
fn dispatch(method: &str, params: &Value, inner: &Arc<DaemonInner>) -> Result<Value, Value> {
    // Extract + verify the token once for protected methods.
    let record = |scope: crate::apikeys::Scope| -> Result<crate::store::ApiKeyRecord, Value> {
        let token = params
            .get("token")
            .and_then(Value::as_str)
            .ok_or_else(|| json_error(-32000, "missing token", json!("params.token required")))?;
        drive::verify_api_key_scoped(token, scope).map_err(|e| json_error(-32000, &e, Value::Null))
    };

    match method {
        "ping" => Ok(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "vaultUnlocked": inner.vault.lock().unwrap().is_some(),
            "sessions": inner.sessions.lock().unwrap().len(),
        })),
        "vault.status" => {
            let _ = record(crate::apikeys::Scope::Vault)?;
            let status = crate::vault::auto_unlock_status();
            Ok(json!({
                "configured": status.configured,
                "configuredKeyId": status.key_id,
                "keyRegistered": status.key_registered,
                "unlockedInDaemon": inner.vault.lock().unwrap().is_some(),
            }))
        }
        "vault.unlock" => {
            record(crate::apikeys::Scope::Vault)?;
            let handle =
                crate::vault::headless_unlock().map_err(|e| json_error(-32000, &e, Value::Null))?;
            let id = handle.id().to_string();
            *inner.vault.lock().unwrap() = Some(handle);
            inner.emit("vault.unlock", format!("key {id}"));
            Ok(json!({"unlocked": true, "keyId": id}))
        }
        "vault.lock" => {
            record(crate::apikeys::Scope::Vault)?;
            if let Some(h) = inner.vault.lock().unwrap().take() {
                drop(h); // VaultKeyHandle::drop zeroizes the key
            }
            inner.emit("vault.lock", "vault key dropped".into());
            Ok(json!({"unlocked": false}))
        }
        "session.open" => {
            record(crate::apikeys::Scope::Exec)?;
            let path = params
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| json_error(-32602, "invalid params", json!("path required")))?;
            session_open(inner, path)
        }
        "session.exec" => {
            record(crate::apikeys::Scope::Exec)?;
            let id = params
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| json_error(-32602, "invalid params", json!("id required")))?;
            let command = params
                .get("command")
                .and_then(Value::as_str)
                .ok_or_else(|| json_error(-32602, "invalid params", json!("command required")))?;
            let timeout = params.get("timeout").and_then(Value::as_u64).unwrap_or(30);
            session_exec(inner, id, command, timeout)
        }
        "session.read" => {
            record(crate::apikeys::Scope::Exec)?;
            let id = params
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| json_error(-32602, "invalid params", json!("id required")))?;
            session_read(inner, id)
        }
        "session.close" => {
            record(crate::apikeys::Scope::Exec)?;
            let id = params
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| json_error(-32602, "invalid params", json!("id required")))?;
            session_close(inner, id)
        }
        "sessions.list" => {
            record(crate::apikeys::Scope::Exec)?;
            let map = inner.sessions.lock().unwrap();
            let list: Vec<Value> = map
                .values()
                .map(|s| {
                    json!({
                        "id": s.path_key,
                        "target": s.target,
                        "alive": !s.dead.load(Ordering::Acquire),
                    })
                })
                .collect();
            Ok(json!(list))
        }
        "events.list" => {
            record(crate::apikeys::Scope::All)?;
            let since = params.get("since").and_then(Value::as_u64).unwrap_or(0);
            let events = inner.events.lock().unwrap();
            let list: Vec<Event> = events.iter().filter(|e| e.seq > since).cloned().collect();
            Ok(serde_json::to_value(&list).unwrap_or(json!([])))
        }
        other => Err(json_error(
            -32601,
            "method not found",
            json!(format!("unknown method: {other}")),
        )),
    }
}

/* ------------------------------ sessions --------------------------------- */

static SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

fn session_open(inner: &Arc<DaemonInner>, path: &str) -> Result<Value, Value> {
    let node = drive::resolve_session(path).map_err(|e| json_error(-32000, &e, Value::Null))?;
    if node.node_type != crate::model::KIND_CONNECTION || node.hostname.trim().is_empty() {
        return Err(json_error(-32000, "not a connection node", Value::Null));
    }
    let path_key: String = path
        .split('/')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("/");
    // Vault handle (persistent) first, fall back to the per-call path.
    let password: Option<String> = if let Some(h) = inner.vault.lock().unwrap().as_ref() {
        h.password_for(&path_key)
            .map_err(|e| json_error(-32000, &e, Value::Null))?
    } else {
        drive::session_password(&path_key).map_err(|e| json_error(-32000, &e, Value::Null))?
    };

    let spec = drive::spec_from_node(&node);
    let auth = crate::store::get_ui_settings().auth;
    let mut effective = spec.clone();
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

    let mut argv = effective.ssh_args();
    let host = argv.pop().unwrap_or_default();
    if identities_only {
        argv.push("-o".into());
        argv.push("IdentitiesOnly=yes".into());
    }
    if askpass_password.is_none() {
        argv.push("-o".into());
        argv.push("BatchMode=yes".into());
    }
    argv.push(host);

    let mut cmd = std::process::Command::new("ssh");
    for a in &argv {
        cmd.arg(a);
    }
    if let Some(sock) = agent_socket {
        cmd.env("SSH_AUTH_SOCK", sock);
    }
    let mut askpass_guard: Option<crate::pty::AskPassFile> = None;
    if let Some(pw) = askpass_password {
        let token = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
        let (helper, file) = crate::pty::askpass_setup("daemon", &pw, token)
            .map_err(|e| json_error(-32000, &e, Value::Null))?;
        cmd.env("SSH_ASKPASS", &helper);
        cmd.env("SSH_ASKPASS_REQUIRE", "force");
        cmd.env("DISPLAY", ":0");
        cmd.env("NX_PTY_ASKPASS_FILE", &file);
        askpass_guard = Some(crate::pty::AskPassFile(Some(file)));
    }
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| json_error(-32000, &format!("failed to spawn ssh: {e}"), Value::Null))?;
    let stdin = child.stdin.take().expect("stdin piped");
    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");

    let out = Arc::new(Mutex::new(SessionBuffer::default()));
    let progress = Arc::new(Condvar::new());
    // Reader threads feed the bounded shared buffers and wake exec waiters.
    {
        let out = Arc::clone(&out);
        let progress = progress.clone();
        std::thread::spawn(move || {
            read_session_lines(BufReader::new(stdout), out, Some(progress));
        });
    }
    let err = Arc::new(Mutex::new(SessionBuffer::default()));
    {
        let err = Arc::clone(&err);
        std::thread::spawn(move || {
            read_session_lines(BufReader::new(stderr), err, None);
        });
    }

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
    let id = format!("s{}", SESSION_SEQ.fetch_add(1, Ordering::Relaxed));
    let session = Arc::new(DaemonSession {
        path_key,
        target: target.clone(),
        stdin: Mutex::new(stdin),
        out,
        err,
        progress,
        dead: AtomicBool::new(false),
        child: Mutex::new(Some(child)),
        askpass_file: Mutex::new(askpass_guard),
    });
    // Watcher: reap the ssh child when it exits so no zombie accumulates,
    // and flip `dead` so list/exec/read stop reporting it as alive.
    {
        let s = Arc::clone(&session);
        let inner_w = Arc::clone(inner);
        let watch_id = id.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let mut guard = match s.child.lock() {
                    Ok(g) => g,
                    Err(_) => return,
                };
                match guard.as_mut().map(|c| c.try_wait()) {
                    Some(Ok(Some(_status))) => {
                        guard.take(); // reaped
                        drop(guard);
                        s.dead.store(true, Ordering::Release);
                        s.progress.notify_all();
                        inner_w.emit("session.exit", watch_id);
                        return;
                    }
                    Some(Ok(None)) => {}
                    Some(Err(_)) => {
                        guard.take();
                        drop(guard);
                        s.dead.store(true, Ordering::Release);
                        s.progress.notify_all();
                        return;
                    }
                    None => return, // already reaped/closed
                }
            }
        });
    }
    inner.sessions.lock().unwrap().insert(id.clone(), session);
    inner.emit("session.open", format!("{id} -> {path}"));
    Ok(json!({"id": id, "target": target}))
}

/// Run one command inside the persistent shell. Protocol: send the command,
/// then an `echo` completion marker carrying the exit status; wait for the
/// marker line, return the lines before it plus the status.
fn session_exec(
    inner: &Arc<DaemonInner>,
    id: &str,
    command: &str,
    timeout_secs: u64,
) -> Result<Value, Value> {
    // The exec protocol is line-based: the command is written as a single line
    // followed by the marker echo. Embedded newlines would run extra lines
    // ahead of the marker, so reject them at the API boundary.
    if command.contains('\n') || command.contains('\r') {
        return Err(json_error(
            -32602,
            "command must not contain newlines",
            Value::Null,
        ));
    }
    let sess =
        {
            let map = inner.sessions.lock().unwrap();
            Arc::clone(map.get(id).ok_or_else(|| {
                json_error(-32000, &format!("unknown session id {id}"), Value::Null)
            })?)
        };
    if sess.dead.load(Ordering::Acquire) {
        return Err(json_error(-32000, "session is dead", Value::Null));
    }
    // Absolute position in the stdout stream where this command starts.
    let start = sess.out.lock().unwrap().end_seq();
    let marker = format!("NX_DONE_{}", SESSION_SEQ.fetch_add(1, Ordering::Relaxed));
    {
        let mut stdin = sess.stdin.lock().unwrap();
        writeln!(stdin, "{command}")
            .map_err(|e| json_error(-32000, &e.to_string(), Value::Null))?;
        writeln!(stdin, "echo {marker}_$?")
            .map_err(|e| json_error(-32000, &e.to_string(), Value::Null))?;
        stdin
            .flush()
            .map_err(|e| json_error(-32000, &e.to_string(), Value::Null))?;
    }

    // Wait for the marker with a deadline; the condvar is notified on any
    // new stdout line.
    let deadline = std::time::Instant::now() + Duration::from_secs(timeout_secs.max(1));
    let mut out = sess.out.lock().unwrap();
    loop {
        if let Some((idx, marker_text)) = out.find_marker(start, &marker) {
            let marker_seq = out.base + idx as u64;
            let stdout = out.lines_between(start, marker_seq);
            let truncated = out.dropped;
            out.take_through(idx);
            out.dropped = false;
            let exit = marker_text
                .rsplit('_')
                .next()
                .and_then(|c| c.parse::<i32>().ok());
            drop(out);
            let (stderr, err_truncated) = sess.err.lock().unwrap().take_all();
            inner.emit(
                "session.exec",
                format!("{id} exit={:?}", exit.unwrap_or(-1)),
            );
            let mut stdout = stdout;
            if truncated {
                stdout.insert(0, TRUNCATION_MARKER.to_string());
            }
            let mut stderr = stderr;
            if err_truncated {
                stderr.insert(0, TRUNCATION_MARKER.to_string());
            }
            return Ok(json!({
                "id": id,
                "exit": exit,
                "stdout": stdout,
                "stderr": stderr,
            }));
        }
        let remaining = deadline.checked_duration_since(std::time::Instant::now());
        let Some(wait) = remaining else {
            out.take_all();
            drop(out);
            let _ = sess.err.lock().unwrap().take_all();
            return Err(json_error(
                -32000,
                "timed out waiting for command completion",
                Value::Null,
            ));
        };
        let (guard, _) = sess
            .progress
            .wait_timeout(out, wait)
            .map_err(|_| json_error(-32000, "session buffer poisoned", Value::Null))?;
        out = guard;
        if sess.dead.load(Ordering::Acquire) {
            out.take_all();
            drop(out);
            let _ = sess.err.lock().unwrap().take_all();
            return Err(json_error(
                -32000,
                "session died while command was running",
                Value::Null,
            ));
        }
    }
}

/// Drain buffered output since the last read (non-blocking).
fn session_read(inner: &Arc<DaemonInner>, id: &str) -> Result<Value, Value> {
    let sess =
        {
            let map = inner.sessions.lock().unwrap();
            Arc::clone(map.get(id).ok_or_else(|| {
                json_error(-32000, &format!("unknown session id {id}"), Value::Null)
            })?)
        };
    let (mut stdout, out_truncated) = sess.out.lock().unwrap().take_all();
    let (mut stderr, err_truncated) = sess.err.lock().unwrap().take_all();
    if out_truncated {
        stdout.insert(0, TRUNCATION_MARKER.to_string());
    }
    if err_truncated {
        stderr.insert(0, TRUNCATION_MARKER.to_string());
    }
    Ok(json!({
        "id": id,
        "alive": !sess.dead.load(Ordering::Acquire),
        "stdout": stdout,
        "stderr": stderr,
    }))
}

fn session_close(inner: &Arc<DaemonInner>, id: &str) -> Result<Value, Value> {
    let sess = {
        let mut map = inner.sessions.lock().unwrap();
        map.remove(id)
            .ok_or_else(|| json_error(-32000, &format!("unknown session id {id}"), Value::Null))?
    };
    sess.dead.store(true, Ordering::Release);
    // Kill and reap the ssh child (it also releases the session's
    // askpass file when the last Arc drops).
    if let Some(mut child) = sess.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    // Drop the askpass file explicitly (also happens on sess drop): ssh
    // may still have been reading it until now.
    if let Some(guard) = sess
        .askpass_file
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    {
        drop(guard);
    }
    sess.progress.notify_all();
    drop(sess);
    inner.emit("session.close", id.to_string());
    Ok(json!({"closed": id}))
}

/* --------------------------------- tests --------------------------------- */

#[cfg(test)]
mod tests {
    use super::*;

    fn dispatch_json(method: &str, params: Value) -> Result<Value, Value> {
        let inner = Arc::new(DaemonInner {
            vault: Mutex::new(None),
            sessions: Mutex::new(HashMap::new()),
            events: Mutex::new(VecDeque::new()),
            seq: AtomicU64::new(1),
        });
        dispatch(method, &params, &inner)
    }

    #[test]
    fn ping_needs_no_token_and_reports_state() {
        let r = dispatch_json("ping", json!({})).unwrap();
        assert_eq!(r["vaultUnlocked"], json!(false));
        assert!(r["version"].as_str().is_some());
    }

    #[test]
    fn protected_methods_demand_a_token() {
        let e = dispatch_json("vault.status", json!({})).unwrap_err();
        assert_eq!(e["code"], -32000);
        assert!(e["message"].as_str().unwrap().contains("token"));
    }

    #[test]
    fn unknown_methods_are_method_not_found() {
        let e = dispatch_json("nope", json!({})).unwrap_err();
        assert_eq!(e["code"], -32601);
    }

    #[test]
    fn parse_and_shape_errors() {
        let resp = handle_line(
            "not json",
            &Arc::new(DaemonInner {
                vault: Mutex::new(None),
                sessions: Mutex::new(HashMap::new()),
                events: Mutex::new(VecDeque::new()),
                seq: AtomicU64::new(1),
            }),
        );
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["error"]["code"], -32700);

        let resp = handle_line(
            r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#,
            &Arc::new(DaemonInner {
                vault: Mutex::new(None),
                sessions: Mutex::new(HashMap::new()),
                events: Mutex::new(VecDeque::new()),
                seq: AtomicU64::new(1),
            }),
        );
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["id"], json!(7));
        assert!(v["result"].is_object());
    }

    #[test]
    fn notifications_produce_no_response() {
        let resp = handle_line(
            r#"{"jsonrpc":"2.0","method":"ping"}"#,
            &Arc::new(DaemonInner {
                vault: Mutex::new(None),
                sessions: Mutex::new(HashMap::new()),
                events: Mutex::new(VecDeque::new()),
                seq: AtomicU64::new(1),
            }),
        );
        assert!(resp.is_empty());
    }

    #[test]
    fn events_ring_and_seq() {
        let inner = Arc::new(DaemonInner {
            vault: Mutex::new(None),
            sessions: Mutex::new(HashMap::new()),
            events: Mutex::new(VecDeque::new()),
            seq: AtomicU64::new(1),
        });
        for i in 0..1100 {
            inner.emit("t", format!("e{i}"));
        }
        let events = inner.events.lock().unwrap();
        assert_eq!(events.len(), 1000);
        assert_eq!(events.front().unwrap().detail, "e100");
        assert_eq!(events.back().unwrap().detail, "e1099");
        assert_eq!(events.back().unwrap().seq, 1100);
    }

    #[test]
    fn session_methods_reject_unknown_ids() {
        let inner = Arc::new(DaemonInner {
            vault: Mutex::new(None),
            sessions: Mutex::new(HashMap::new()),
            events: Mutex::new(VecDeque::new()),
            seq: AtomicU64::new(1),
        });
        let e = session_read(&inner, "nope").unwrap_err();
        assert_eq!(e["code"], -32000);
        let e = session_close(&inner, "nope").unwrap_err();
        assert_eq!(e["code"], -32000);
    }

    #[test]
    fn exec_rejects_newlines_in_command() {
        let inner = Arc::new(DaemonInner {
            vault: Mutex::new(None),
            sessions: Mutex::new(HashMap::new()),
            events: Mutex::new(VecDeque::new()),
            seq: AtomicU64::new(1),
        });
        for cmd in ["echo hi\necho pwned", "echo hi\recho pwned"] {
            let e = session_exec(&inner, "s0", cmd, 1).unwrap_err();
            assert_eq!(e["code"], -32602);
            assert!(e["message"].as_str().unwrap().contains("newline"));
        }
    }

    #[test]
    fn session_buffer_caps_lines_and_records_truncation() {
        let mut b = SessionBuffer::default();
        for i in 0..(MAX_SESSION_LINES + 50) {
            b.push(format!("line {i}"));
        }
        assert_eq!(b.lines.len(), MAX_SESSION_LINES);
        assert!(b.dropped);
        assert_eq!(b.lines[0], "line 50");
        assert!(b.bytes <= MAX_SESSION_BYTES + MAX_SESSION_LINE_BYTES);
        // A marker pushed after a flood is still found even though older
        // lines (including ones before the exec start) were evicted.
        let start = b.end_seq();
        for i in 0..(MAX_SESSION_LINES + 10) {
            b.push(format!("flood {i}"));
        }
        b.push("NX_DONE_1_0".into());
        let (idx, text) = b.find_marker(start, "NX_DONE_1_").expect("marker found");
        assert_eq!(text, "NX_DONE_1_0");
        let before = b.lines_between(start, b.base + idx as u64);
        assert_eq!(before.len(), MAX_SESSION_LINES - 1);
        let (all, dropped) = b.take_all();
        assert!(dropped);
        assert!(all.len() <= MAX_SESSION_LINES);
        assert!(!b.dropped);
    }

    #[test]
    fn session_buffer_truncates_giant_single_line() {
        let mut b = SessionBuffer::default();
        b.push("x".repeat(MAX_SESSION_LINE_BYTES * 2));
        assert!(b.lines[0].len() <= MAX_SESSION_LINE_BYTES + 40);
        assert!(
            b.lines[0].ends_with("…[line truncated]") || b.lines[0].ends_with("[line truncated]")
        );
    }
}
