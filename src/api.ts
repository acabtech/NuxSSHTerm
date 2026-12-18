// Thin wrappers over the Tauri command surface (src-tauri/src/lib.rs).
import { invoke } from "@tauri-apps/api/core";
import { getVersion } from "@tauri-apps/api/app";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { LaunchSpec, SessionNode, UiSettings } from "./types";

export const loadTree = () => invoke<SessionNode[]>("load_tree");
export const saveTree = (tree: SessionNode[]) => invoke<void>("save_tree", { tree });
export const getConfigDir = () => invoke<string>("config_dir");

// App version from the Tauri runtime (single source of truth: tauri.conf.json).
export const appVersion = () => getVersion();

// ---- Optional integrations (issues #22, #23) ----
export interface AutoUnlockStatus {
  configured: boolean;
  keyId: string;
  keyRegistered: boolean;
}
export const vaultAutoUnlockStatus = () =>
  invoke<AutoUnlockStatus>("vault_auto_unlock_status");
export const vaultAutoUnlockEnable = (master: string, key: string) =>
  invoke<string>("vault_auto_unlock_enable", { master, key });
export const vaultAutoUnlockDisable = () =>
  invoke<void>("vault_auto_unlock_disable");
export const vaultUnlockAuto = () => invoke<void>("vault_unlock_auto");

export interface OmarchyStatus {
  available: boolean;
  menuPath: string;
  published: number;
}
export const omarchyStatus = () => invoke<OmarchyStatus>("omarchy_status");
export const omarchySync = () => invoke<number>("omarchy_sync");
/** Consume a `--session <path>` launch request written before the GUI started. */
export const takePendingSession = () =>
  invoke<string | null>("take_pending_session");

// ---- v0.5.0: persisted UI chrome settings ----
export const getUiSettings = () => invoke<UiSettings>("get_ui_settings");
export const setUiSettings = (ui: UiSettings) => invoke<void>("set_ui_settings", { ui });

// ---- Workspace persistence (issue #15) ----
export const getWorkspace = () => invoke<unknown | null>("get_workspace");
export const setWorkspace = (v: unknown) => invoke<void>("set_workspace", { v });

// ---- API keys for programmatic access (issue #25) ----
export interface ApiKeyRecord {
  id: string;
  name: string;
  keyHash: string;
  created: string;
  lastUsed: string;
}
export const apiKeysList = () => invoke<ApiKeyRecord[]>("api_key_list");
export const apiKeyCreate = (name: string) =>
  invoke<[string, ApiKeyRecord]>("api_key_create", { name }).then(([key, record]) => ({
    key,
    record,
  }));
export const apiKeyRevoke = (id: string) => invoke<boolean>("api_key_revoke", { id });
export const importConnectionsFile = (path: string) =>
  invoke<SessionNode[]>("import_connections_file", { path });
export const exportConnectionsFile = (path: string, tree: SessionNode[]) =>
  invoke<void>("export_connections_file", { path, tree });

// ---- Phase 2: sessions + keys import wizard ----
export interface ImportPreview {
  format: string;
  count: number;
  /** preview tree — passwords already stripped (they travel in `passwords`) */
  nodes: SessionNode[];
  /** path key (ancestor names joined by "/") -> password, for the vault */
  passwords: Record<string, string>;
  warnings: string[];
  /** encrypted passwords are present but need the WinSSHTerm master password */
  needs_master_password: boolean;
  /** number of encrypted password values found in the source */
  encrypted_passwords: number;
}
export interface ConvertedKey {
  original: string;
  converted: string;
  /** true when the target .pem already existed (no puttygen run) */
  was_already: boolean;
}
export const importSessionsFile = (path: string, masterPassword?: string | null) =>
  invoke<ImportPreview>("import_sessions_file", {
    path,
    masterPassword: masterPassword || null,
  });
export const puttygenAvailable = () => invoke<boolean>("puttygen_available");
export const convertPpk = (source: string) =>
  invoke<ConvertedKey>("convert_ppk", { source });
export const keepassxcAvailable = () => invoke<boolean>("keepassxc_available");

// ppk conversion log stored inside the vault
export const vaultGetPpkMap = () =>
  invoke<Record<string, string>>("vault_get_ppk_map");
export const vaultPutPpkImport = (original: string, converted: string) =>
  invoke<void>("vault_put_ppk_import", { original, converted });

// ---- Encrypted vault (Phase 1) ----
export interface VaultStatus {
  initialized: boolean;
  unlocked: boolean;
}
export const getVaultStatus = () => invoke<VaultStatus>("vault_status");
export const vaultInit = (master: string) => invoke<void>("vault_init", { master });
export const vaultUnlock = (master: string) => invoke<void>("vault_unlock", { master });
export const vaultLock = () => invoke<void>("vault_lock");
export const vaultReset = () => invoke<void>("vault_reset");
export const vaultGetPasswords = () =>
  invoke<Record<string, string>>("vault_get_passwords");
export const vaultPutPassword = (path: string, password: string) =>
  invoke<void>("vault_put_password", { path, password });
export const vaultRemovePassword = (path: string) =>
  invoke<void>("vault_remove_password", { path });
/** Fetch one vault password entry by path key (undefined when absent). */
export const vaultGetPassword = async (path: string): Promise<string | undefined> => {
  const map = await vaultGetPasswords();
  return map[path];
};

export const ptyOpen = (
  id: string,
  spec: LaunchSpec,
  cols: number,
  rows: number,
  password?: string,
) => invoke<void>("pty_open", { id, spec, cols, rows, password: password || null });
export const ptyWrite = (id: string, data: string) =>
  invoke<void>("pty_write", { id, data });
export const ptyResize = (id: string, cols: number, rows: number) =>
  invoke<void>("pty_resize", { id, cols, rows });
export const ptyClose = (id: string) => invoke<void>("pty_close", { id });

export interface PtyDataEvent {
  id: string;
  /** base64-encoded raw PTY bytes (binary-safe across chunk boundaries). */
  data: string;
}
export interface PtyExitEvent {
  id: string;
  status: string;
}

export const onPtyData = (cb: (e: PtyDataEvent) => void): Promise<UnlistenFn> =>
  listen<PtyDataEvent>("pty-data", (ev) => cb(ev.payload));
export const onPtyExit = (cb: (e: PtyExitEvent) => void): Promise<UnlistenFn> =>
  listen<PtyExitEvent>("pty-exit", (ev) => cb(ev.payload));

/** Decode a base64 string (from `pty-data`) into raw bytes for xterm.js. */
export function base64ToBytes(b64: string): Uint8Array {
  const bin = atob(b64);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  return bytes;
}

// ---- Phase 3: SFTP commander (persistent sftp child per tab) ----

export interface SftpEntry {
  name: string;
  path: string;
  perms: string;
  nlink: string;
  owner: string;
  group: string;
  size: number;
  mtime: string;
  is_dir: boolean;
  is_link: boolean;
}

export interface LocalEntry {
  name: string;
  is_dir: boolean;
  is_link: boolean;
  size: number;
  mtime: string;
  perms: string;
}

export interface SftpExecOutput {
  out: string[];
  err: string[];
}

export type SftpOp =
  | { op: "mkdir"; path: string }
  | { op: "rmdir"; path: string }
  | { op: "rm"; path: string }
  | { op: "rename"; from: string; to: string }
  | { op: "chmod"; mode: string; path: string }
  | { op: "chown"; uid: string; path: string }
  | { op: "symlink"; target: string; link: string }
  | { op: "get"; remote: string; local: string }
  | { op: "put"; local: string; remote: string }
  | { op: "rm_r"; path: string; is_dir: boolean };

export const homeDir = () => invoke<string>("home_dir");
export const sftpOpen = (id: string, spec: LaunchSpec, password?: string) =>
  invoke<string>("sftp_open", { id, spec, password });
export const sftpClose = (id: string) => invoke<void>("sftp_close", { id });
export const sftpList = (id: string, path: string, timeoutSecs?: number) =>
  invoke<SftpEntry[]>("sftp_list", { id, path, timeoutSecs });
export const sftpOp = (id: string, op: SftpOp, timeoutSecs?: number) =>
  invoke<SftpExecOutput>("sftp_op", { id, op, timeoutSecs });
export const localList = (path: string) =>
  invoke<LocalEntry[]>("local_list", { path });
export const localMkdir = (path: string) => invoke<void>("local_mkdir", { path });
export const localRmdir = (path: string) => invoke<void>("local_rmdir", { path });
export const localRm = (path: string) => invoke<void>("local_rm", { path });
export const localRename = (from: string, to: string) =>
  invoke<void>("local_rename", { from, to });
export const localRemove = (path: string, isDir: boolean) =>
  invoke<void>("local_remove", { path, isDir });

// ---- Phase 4: key manager (Pageant equivalent) ----

export interface AgentKey {
  bits: string;
  fingerprint: string;
  comment: string;
  key_type: string;
  /** key path this identity was added from ("" when added by another tool). */
  source_path: string;
}

export interface AgentStatus {
  present: boolean;
  ours: boolean;
  socket: string | null;
  keys: AgentKey[];
}

export interface AddKeyResult {
  added: boolean;
  needs_passphrase: boolean;
  message: string;
}

export const agentStatus = () => invoke<AgentStatus>("agent_status");
export const agentStart = () => invoke<AgentStatus>("agent_start");
export const agentStop = () => invoke<void>("agent_stop");
export const agentAdd = (key: string, passphrase?: string) =>
  invoke<AddKeyResult>("agent_add", { key, passphrase });
export const agentRemove = (key: string) => invoke<void>("agent_remove", { key });
export const agentRemoveAll = () => invoke<void>("agent_remove_all");
