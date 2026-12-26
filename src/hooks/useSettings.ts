import { useCallback, useEffect, useRef, useState } from "react";
import { getUiSettings, setUiSettings } from "../api";
import { normalizeHexColor } from "../lib/color";
import type { AutoUnlockSource, AuthSettings, SidebarSettings } from "../types";
import {
  DEFAULT_UI_SETTINGS,
  type CursorStyle,
  type TransferSettings,
  type UiSettings,
} from "../types";

const CURSOR_STYLES: readonly CursorStyle[] = ["block", "underline", "bar"];
const BELL_STYLES: readonly UiSettings["terminal"]["bellStyle"][] = ["none", "visual", "sound", "both"];
const AUTO_UNLOCK_SOURCES: readonly AutoUnlockSource[] = ["none", "env", "file"];

function normalizeCursorStyle(v: unknown): CursorStyle {
  return CURSOR_STYLES.includes(v as CursorStyle) ? (v as CursorStyle) : DEFAULT_UI_SETTINGS.terminal.cursorStyle;
}

function normalizeBellStyle(v: unknown): UiSettings["terminal"]["bellStyle"] {
  return BELL_STYLES.includes(v as UiSettings["terminal"]["bellStyle"]) ? (v as UiSettings["terminal"]["bellStyle"]) : DEFAULT_UI_SETTINGS.terminal.bellStyle;
}

/**
 * Owns the persisted UI chrome settings (v0.5.0 modernization): density,
 * font scale, accent color, configuration-rail visibility, and terminal preferences.
 *
 * On mount the settings load from the Tauri backend; a failing load (e.g. when
 * the frontend runs outside Tauri) silently falls back to defaults so the UI
 * still works. Changes are written through to disk, debounced, so rapid edits
 * (sliders, typing) don't spam the backend.
 */
export function useSettings(notify: (msg: string, kind?: "info" | "success" | "error") => void) {
  const [ui, setUi] = useState<UiSettings>(DEFAULT_UI_SETTINGS);
  const loaded = useRef(false);
  const [loadedState, setLoadedState] = useState(false);

  useEffect(() => {
    (async () => {
      try {
        const s = await getUiSettings();
        const sidebar: SidebarSettings = {
          ...DEFAULT_UI_SETTINGS.sidebar,
          ...(s.sidebar ?? {}),
          width: clampSidebarWidth((s.sidebar ?? DEFAULT_UI_SETTINGS.sidebar).width),
        };
        const authRaw = ((s as Partial<UiSettings>).auth ?? {}) as Partial<AuthSettings> & { agentFallbackSecs?: number };
        const ORDERS: readonly AuthSettings["authOrder"][] = ["credential_first", "agent_first", "agent_only"];
        const auth: AuthSettings = {
          ...DEFAULT_UI_SETTINGS.auth,
          ...authRaw,
          authOrder: ORDERS.includes(authRaw.authOrder as AuthSettings["authOrder"])
            ? (authRaw.authOrder as AuthSettings["authOrder"])
            : DEFAULT_UI_SETTINGS.auth.authOrder,
        };
        // Migrate the legacy timed fallback (issue #12): it only ever acted as
        // on/off at runtime, so fold any nonzero delay into the boolean.
        if (typeof auth.agentFallback !== "boolean") {
          auth.agentFallback =
            typeof authRaw.agentFallbackSecs === "number"
              ? authRaw.agentFallbackSecs > 0
              : DEFAULT_UI_SETTINGS.auth.agentFallback;
        }
        const merged = {
          ...DEFAULT_UI_SETTINGS,
          ...s,
          terminal: { ...DEFAULT_UI_SETTINGS.terminal, ...(s.terminal ?? {}) },
          transfer: { ...DEFAULT_UI_SETTINGS.transfer, ...(s.transfer ?? {}) },
          sidebar,
          auth,
        };
        merged.terminal.fontFamily =
          typeof merged.terminal.fontFamily === "string" && merged.terminal.fontFamily.trim()
            ? merged.terminal.fontFamily
            : DEFAULT_UI_SETTINGS.terminal.fontFamily;
        merged.restoreTabs = Boolean(merged.restoreTabs);
        merged.accentColor = normalizeHexColor(merged.accentColor);
        merged.terminal.cursorStyle = normalizeCursorStyle(merged.terminal.cursorStyle);
        merged.terminal.bellStyle = normalizeBellStyle((merged.terminal as UiSettings["terminal"]).bellStyle);
        const lockMins = Number((merged as UiSettings).vaultAutoLockMinutes);
        merged.vaultAutoLockMinutes =
          Number.isFinite(lockMins) && lockMins >= 0
            ? Math.round(lockMins)
            : DEFAULT_UI_SETTINGS.vaultAutoLockMinutes;
        merged.vaultAutoUnlockEnabled = Boolean((merged as UiSettings).vaultAutoUnlockEnabled);
        merged.vaultAutoUnlockSource = AUTO_UNLOCK_SOURCES.includes(
          (merged as UiSettings).vaultAutoUnlockSource as AutoUnlockSource,
        )
          ? (merged as UiSettings).vaultAutoUnlockSource
          : DEFAULT_UI_SETTINGS.vaultAutoUnlockSource;
        for (const key of ["vaultAutoUnlockKeyId", "vaultAutoUnlockEnvVar", "vaultAutoUnlockFilePath"] as const) {
          merged[key] =
            typeof (merged as UiSettings)[key] === "string"
              ? (merged as UiSettings)[key]
              : DEFAULT_UI_SETTINGS[key];
        }
        merged.omarchyMenuIntegration = Boolean((merged as UiSettings).omarchyMenuIntegration);
        merged.defaultForwardAgent = Boolean((merged as UiSettings).defaultForwardAgent);
        merged.defaultPrivateKey =
          typeof (merged as UiSettings).defaultPrivateKey === "string"
            ? (merged as UiSettings).defaultPrivateKey
            : DEFAULT_UI_SETTINGS.defaultPrivateKey;
        const minPane = Number((merged as UiSettings).minPaneSize);
        merged.minPaneSize =
          Number.isFinite(minPane) && minPane >= 5 && minPane <= 40
            ? Math.round(minPane)
            : DEFAULT_UI_SETTINGS.minPaneSize;
        const minZoomed = Number((merged as UiSettings).minimizedPaneSize);
        merged.minimizedPaneSize =
          Number.isFinite(minZoomed) && minZoomed >= 2 && minZoomed <= 40
            ? Math.round(minZoomed)
            : DEFAULT_UI_SETTINGS.minimizedPaneSize;
        setUi(merged);
      } catch {
        // not running under Tauri (vite dev alone) — keep defaults
      } finally {
        loaded.current = true;
        setLoadedState(true);
      }
    })();
  }, []);

  // Debounced write-through whenever settings change (after initial load).
  useEffect(() => {
    if (!loaded.current) return;
    const h = window.setTimeout(() => {
      void setUiSettings(ui).catch(() => {});
    }, 500);
    return () => window.clearTimeout(h);
  }, [ui]);

  const update = useCallback((patch: Partial<UiSettings>) => {
    setUi((prev) => ({ ...prev, ...patch }));
  }, []);

  const updateTerminal = useCallback((patch: Partial<UiSettings["terminal"]>) => {
    setUi((prev) => ({ ...prev, terminal: { ...prev.terminal, ...patch } }));
  }, []);

  const updateTransfer = useCallback((patch: Partial<TransferSettings>) => {
    setUi((prev) => ({ ...prev, transfer: { ...prev.transfer, ...patch } }));
  }, []);

  const updateSidebar = useCallback((patch: Partial<SidebarSettings>) => {
    setUi((prev) => ({ ...prev, sidebar: { ...prev.sidebar, ...patch } }));
  }, []);

  const updateAuth = useCallback((patch: Partial<AuthSettings>) => {
    setUi((prev) => ({ ...prev, auth: { ...prev.auth, ...patch } }));
  }, []);

  const save = useCallback(async () => {
    if (!loadedState) {
      notify("Settings are still loading — try again in a moment", "error");
      return;
    }
    try {
      await setUiSettings(ui);
      notify("Settings saved", "success");
    } catch (e) {
      notify(`Could not save settings: ${String(e)}`, "error");
    }
  }, [ui, notify, loadedState]);

  return { ui, loaded: loadedState, update, updateTerminal, updateTransfer, updateSidebar, updateAuth, save };
}

/** Clamp the persisted sidebar width into the valid range (200–560 px). */
export function clampSidebarWidth(w: number): number {
  const n = Math.round(Number(w));
  if (!Number.isFinite(n)) return 320;
  return Math.min(Math.max(n, 200), 560);
}
