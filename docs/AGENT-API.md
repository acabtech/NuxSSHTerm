# NuxSSHTerm Agent API — the automation surface contract

NuxSSHTerm is driveable without the GUI: scripts, cron jobs, and LLM agents
operate the same session tree, vault, and connections through the headless
binary. This document is the contract for that surface. Anything documented
here is stable within the `0.x` line; additions are additive, removals and
meaning changes bump the minor version.

## Conventions (all verbs)

- **Identities:** sessions are addressed by their stable `/`-joined tree path
  (exactly what `nuxsshterm paths` / `nuxsshterm list --json` print).
- **Streams:** data on stdout, diagnostics/warnings on stderr as
  `error: …` / `warning: …` objects in JSON mode.
- **Exit codes:** `0` success, `1` runtime error, `2` usage error.
- **JSON:** `--json` switches every data command to machine-readable JSON.
- **Prompts:** none, ever. Missing prerequisites fail fast with a clear error.
  A session that would need an interactive credential fails instead of
  hanging (`-o BatchMode=yes`).
- **Secrets:** never printed. Passwords live only in the encrypted vault and
  are handed to ssh via mode-0600 askpass files that are unlinked after use.

## API keys

```
nuxsshterm apikeys create <name>   # plaintext printed exactly once
nuxsshterm apikeys list            # id/name/created metadata, no secrets
nuxsshterm apikeys revoke <id>
```

- Format: `nxk1_` + 43 base64url chars (32 random bytes).
- Storage: SHA-256 hash only, in `settings.json`. The plaintext is shown once
  at creation and cannot be recovered.
- Verification is constant-time.
- **Trust root rule:** `apikeys create` and `apikeys revoke` require a valid
  key in `NXSSHTERM_API_KEY` once any key is registered. With no keys
  registered, `create` is allowed — that is the bootstrap.
- Automation callers export the key:

  ```
  export NXSSHTERM_API_KEY=nxk1_…
  ```

- Vault auto-unlock (opt-in, configured in the GUI) wraps the vault key with a
  specific registered API key; revoking that key invalidates unattended
  unlocking at the same time.

## Session enumeration

```
nuxsshterm list --json
nuxsshterm paths
nuxsshterm status --json
```

`list --json` items: `{path, type, name, hostname, port, username, …}` —
`path` is the identifier every other verb takes. Folders are listed with
`type: "Container"` and cannot be connected to.

## Running a command on a session

```
nuxsshterm exec <path> [--timeout N] -- <command…> [--json]
```

- Runs `ssh <session args> <command…>` headlessly with the GUI's exact auth
  policy: agent socket export, `IdentitiesOnly` pinning, askpass for the
  vault-stored password.
- No saved password and no agent/key? `-o BatchMode=yes` makes ssh fail
  immediately instead of waiting for a prompt.
- Timeout (default 120 s) kills the process and reports `timedOut: true`.
- **Streaming mode (no `--json`):** ssh inherits your terminal's stdio; the
  exit code is the remote command's exit status — drop-in for shell scripts.
- **JSON mode:** one object on stdout:

  ```json
  {
    "target": "user@host:22",
    "exit": 0,            // null when killed at the timeout
    "timedOut": false,
    "durationMs": 812,
    "stdout": "…",
    "stderr": "…"
  }
  ```

Examples:

```
nuxsshterm exec /servers/web1 -- uptime
nuxsshterm exec /servers/web1 --timeout 30 -- systemctl is-active nginx
nuxsshterm exec /servers/web1 --json -- sh -c 'df -h /; free -m'
```

## One-shot file transfer

```
nuxsshterm sftp <path> ls [dir]           # parsed ls -la entries
nuxsshterm sftp <path> get <remote> [local]
nuxsshterm sftp <path> put <local> [remote]
nuxsshterm sftp <path> rm|mkdir|rmdir <path>
nuxsshterm sftp <path> mv <from> <to>
```

- Session is opened, the operation runs, the session is closed — no state
  lingers between calls.
- `get`/`put` default the second argument to the remote path's basename.
- Timeouts: 30 s for listing/mutation, 300 s for transfers; `--timeout N`
  overrides.
- `ls` JSON: array of `{name, perms, owner, group, size, mtime, isDir,
  isLink}`. Other verbs JSON: `{target, message, durationMs}`.
- Non-JSON `ls` prints `type size perms name` lines; other verbs print the
  confirmation message.

Examples:

```
nuxsshterm sftp /servers/web1 ls /var/www --json
nuxsshterm sftp /servers/web1 get /var/log/app.log .
nuxsshterm sftp /servers/web1 put ./build.tar.gz /tmp
```

## Vault automation

```
nuxsshterm vault status    # auto-unlock configured? key registered?
nuxsshterm vault unlock    # prove the configured key unwraps the vault
```

`vault unlock` verifies credentials in memory only — nothing is persisted or
printed except the key id. Sessions opened in the same process can then use
vault-stored passwords; the unlocked key is zeroized on exit.

## What an agent cannot (yet) do

The phases below are tracked as the agent-driveability roadmap:

- **Phase B — control plane:** `nuxsshterm serve`, a Unix-socket JSON-RPC
  daemon holding a persistent unlocked vault, managing long-lived piped SSH
  sessions (`session.open/write/read/close`), and exposing an event feed —
  API keys as the bearer credential on the wire.
- **Phase C — agent-native:** an MCP server (`nuxsshterm mcp`) exposing the
  same operations as LLM-agent tools, plus API-key scopes, expiry, and
  last-use tracking.
