// App shell (v0.5.0 modernization): dark design-token chrome, tileable
// panes (WorkArea + useLayout), draggable tabs, live settings (useSettings)
// and the new six-menu surface (menuActions).
//
// Mount model: every open tab is mounted EXACTLY ONCE inside a hidden
// `.content-stage` container (so PTY/SFTP sessions survive tab switches,
// tiling changes and the workspace/settings page switch). The visible DOM
// of each tab is relocated with createPortal into its leaf's `.pane-slot`
// — see TabContent.tsx. `activeLeafId` is the single source of truth for
// "which tab is current"; useTabs' own activeTab is synced to it so
// clipboard/paste helpers keep working.

import { useCallback, useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { MenuBar } from "./components/MenuBar";
import { ConfigPanel } from "./components/ConfigPanel";
import { SessionTree, type TreeCallbacks } from "./components/SessionTree";
import { StatusBar } from "./components/StatusBar";
import { TabStrip } from "./components/TabStrip";
import { TabContent } from "./components/TabContent";
import { WorkArea } from "./components/WorkArea";
import { SettingsPage } from "./components/SettingsPage";
import { Icon } from "./components/Icon";
import { ImportWizard } from "./components/ImportWizard";
import { ToastStack } from "./components/Toast";
import { VaultModal, type VaultModalKind } from "./components/VaultModal";
import { KeyManagerModal } from "./components/KeyManagerModal";
import { useSessionTree } from "./hooks/useSessionTree";
import { useTabs } from "./hooks/useTabs";
import { useToasts, type ToastKind } from "./hooks/useToasts";
import { useVault } from "./hooks/useVault";
import { useSettings } from "./hooks/useSettings";
import { useRevealConfigDir } from "./hooks/useRevealConfigDir";
import {
  collectLeaves,
  findLeafByTab,
  hasLeaf,
  moveTabToLeaf,
  neighborLeaf,
  splitLeaf,
  useLayout,
} from "./hooks/useLayout";
import { buildMenus } from "./lib/menuActions";
import { getWorkspace, setWorkspace, takePendingSession, appVersion } from "./api";
import { accentSoftFromHex, normalizeHexColor } from "./lib/color";
import { emptyNode, type SessionNode, type Tab } from "./types";
import {
  applyPasswords,
  clearPasswords,
  connectionRefKeys,
  findPathByKey,
  findPathByRef,
  getAt,
  insertAt,
  moveAt,
  moveBeside,
  passwordKeyMigrations,
  pathIsWithin,
  pathKey,
  removeAt,
  updateAt,
  vaultKeys,
} from "./lib/tree";

const SHORTCUTS = [
  ["Ctrl + T", "New local shell"],
  ["Ctrl + W", "Close current tab"],
  ["Ctrl + Shift + C", "Copy terminal selection"],
  ["Ctrl + V", "Paste into terminal"],
  ["Ctrl + ,", "Toggle Settings page"],
  ["Drag tab → pane", "Move the session (swap)"],
  ["Drag tab → gutter", "Split pane and drop there"],
  ["Drag gutter", "Resize panes"],
];

type Modal =
  | { kind: "path"; action: "export"; title: string; value: string }
  | { kind: "import-sessions" }
  | { kind: "key-manager" }
  | { kind: "info"; title: string; message: string }
  | { kind: "shortcuts" }
  | { kind: "vault-init" }
  | { kind: "vault-unlock" }
  | { kind: "vault-reset" }
  | null;

export default function App() {
  const { toasts, push, dismiss } = useToasts();
  const [notice, setNotice] = useState("Loaded session tree");
  const [modal, setModal] = useState<Modal>(null);
  const [ctx, setCtx] = useState<{ x: number; y: number; path: number[] } | null>(null);
  const [tabCtx, setTabCtx] = useState<{ x: number; y: number; id: string } | null>(null);
  const [page, setPage] = useState<"workspace" | "settings">("workspace");
  // Real app version from the Tauri runtime — never hardcode it in UI text.
  const [appVersionText, setAppVersionText] = useState("");
  useEffect(() => {
    let alive = true;
    appVersion().then((v) => alive && setAppVersionText(v)).catch(() => {});
    return () => {
      alive = false;
    };
  }, []);

  // notify drives both the status-bar line and the toast stack.
  const notify = useCallback(
    (msg: string, kind: ToastKind = "info") => {
      setNotice(msg);
      push(msg, kind);
    },
    [push],
  );

  const {
    ui,
    update: patchUi,
    updateTerminal,
    updateTransfer,
    updateSidebar,
    updateAuth,
    loaded: settingsLoaded,
    save: saveSettings,
    } = useSettings(notify);

  // ---- Connections sidebar: settings-driven width + collapse (issues #10/#7) ----
  const sidebar = ui.sidebar;
  const collapseMode = sidebar.collapseMode === "never" ? "never" : "hover";
  const [railHovered, setRailHovered] = useState(false);
  const railElRef = useRef<HTMLDivElement | null>(null);
  const railCollapseTimer = useRef<number | null>(null);
  const [railResizing, setRailResizing] = useState(false);
  const railDragRef = useRef<{ startX: number; startWidth: number } | null>(null);
  // Rail is expanded when hovered/focused (hover mode) or always pinned (never).
  const railExpanded = collapseMode === "never" || railHovered || railResizing;

  const clearRailCollapseTimer = () => {
    if (railCollapseTimer.current !== null) {
      window.clearTimeout(railCollapseTimer.current);
      railCollapseTimer.current = null;
    }
  };

  const onRailEnter = () => {
    clearRailCollapseTimer();
    setRailHovered(true);
  };
  const onRailLeave = () => {
    if (collapseMode === "never" || railResizing) return;
    clearRailCollapseTimer();
    railCollapseTimer.current = window.setTimeout(() => {
      setRailHovered(false);
      railCollapseTimer.current = null;
    }, Math.max(0, sidebar.collapseDelayMs));
  };

  // Keep hover state coherent if the user switches collapse mode live.
  useEffect(() => {
    if (collapseMode === "never") clearRailCollapseTimer();
  }, [collapseMode]);

  /** Drag-to-resize the expanded sidebar edge (persists width in UiSettings). */
  const startRailResize = (e: React.MouseEvent) => {
    e.preventDefault();
    railDragRef.current = { startX: e.clientX, startWidth: sidebar.width };
    setRailResizing(true);
    document.body.classList.add("rail-resizing");
    const onMove = (ev: MouseEvent) => {
      const d = railDragRef.current;
      if (!d) return;
      const w = Math.min(Math.max(Math.round(d.startWidth + (ev.clientX - d.startX)), 200), 560);
      updateSidebar({ width: w });
    };
    const onUp = () => {
      railDragRef.current = null;
      setRailResizing(false);
      document.body.classList.remove("rail-resizing");
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
    };
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  };
  // ---------------------------------------------------------------------------

  const vault = useVault(notify);
  const {
    status: vaultStatus,
    checking: vaultChecking,
    init: vaultInit,
    unlock: vaultUnlock,
    lock: vaultLock,
    reset: vaultReset,
    getPasswords: vaultGetPasswords,
    putPassword: vaultPutPassword,
    removePassword: vaultRemovePassword,
    getPassword: vaultGetPassword,
  } = vault;

  const treeApi = useSessionTree(notify);
  const {
    tree,
    treeLoaded,
    setTree,
    selectedPath,
    setSelectedPath,
    selected,
    connCount,
    configDir,
    updateNode,
    toggleNode,
    addSession,
    duplicateSelected,
    deleteSelected,
    expandAll,
    toggleFavorite,
    runExport,
  } = treeApi;

  const openConfigFolder = useRevealConfigDir(configDir, notify);

  const tabsApi = useTabs(notify);
  const {
    tabs,
    setActiveTab,
    openSession,
    openCommander,
    openTerminalFromSpec,
    openLocalShell,
    closeTab,
    closeTabKeepActive,
    reorderTabs,
    closeOthers,
    closeAllTabs,
    pasteIntoActive,
    markExited,
  } = tabsApi;

  /* ------------------------------ layout ------------------------------ */

  const { layout, setLayout, split, close: closeLeafId, resize, reconcile, zoomedLeafId, setZoom, toggleZoom, unzoom } = useLayout();
  const [activeLeafId, setActiveLeafId] = useState<string>("l1");

  // leaf slot DOM elements, reported by WorkArea via onSlot.
  const slotEls = useRef(new Map<string, HTMLElement>());
  const [slotsVersion, bumpSlots] = useState(0);

  const onSlot = useCallback((leafId: string, el: HTMLElement | null) => {
    if (el) slotEls.current.set(leafId, el);
    else slotEls.current.delete(leafId);
    bumpSlots((n) => n + 1);
  }, []);

  // The leaf/tab model: activeLeafId is the single source of truth.
  const currentLeaf = collectLeaves(layout).find((l) => l.id === activeLeafId) ?? null;
  const currentTabId = currentLeaf?.tabId ?? null;
  const currentTab = tabs.find((t) => t.id === currentTabId) ?? null;

  // Sync useTabs' own activeTab (clipboard/paste helpers rely on it).
  useEffect(() => {
    setActiveTab(currentTabId);
  }, [currentTabId, setActiveTab]);

  // Reconcile the layout tree whenever the tab set changes: prune leaves of
  // closed tabs, place newly opened tabs (preferring the active leaf).
  const tabIdsKey = tabs.map((t) => t.id).join(",");
  useEffect(() => {
    reconcile(tabs.map((t) => t.id), activeLeafId);
  }, [tabIdsKey]); // eslint-disable-line react-hooks/exhaustive-deps

  // Keep the active leaf valid after any prune/normalize.
  useEffect(() => {
    const leaves = collectLeaves(layout);
    if (!leaves.some((l) => l.id === activeLeafId)) {
      const hit = currentTabId ? findLeafByTab(layout, currentTabId) : null;
      setActiveLeafId(hit ?? leaves[0]?.id ?? "l1");
    }
  }, [layout, activeLeafId, currentTabId]);

  // tabId -> the leaf slot currently showing it (null = parked). TabContent
  // moves its stable per-tab container into this slot imperatively, so
  // changing slots never unmounts the React subtree or disturbs the live
  // PTY/SFTP session behind it.
  const slotForTabId = useMemo(() => {
    const out: Record<string, HTMLElement | null> = {};
    for (const l of collectLeaves(layout)) {
      out[l.tabId ?? ""] = l.tabId ? slotEls.current.get(l.id) ?? null : null;
    }
    return out;
    // slotsVersion re-triggers after callback-refs register new leaf slots
  }, [layout, tabs, page, slotsVersion]);

  /* ---------------- workspace restore (issue #15) ---------------- */

  // Restore once, after settings have actually loaded from disk.
  const settingsLoadedRef = useRef(false);
  const restoringWorkspaceRef = useRef(false);
  const settingsLoadKey = JSON.stringify({ r: ui.restoreTabs, t: ui.terminal });
  useEffect(() => {
    if (!settingsLoaded || settingsLoadedRef.current) return;
    settingsLoadedRef.current = true;
    (async () => {
      try {
        if (!ui.restoreTabs) return;
        const snap = (await getWorkspace()) as {
          tabs?: Tab[];
          layout?: unknown;
          activeLeafId?: string;
        } | null;
        if (snap && Array.isArray(snap.tabs) && snap.tabs.length > 0) {
          const restored = snap.tabs.map((t) => ({ ...t, password: undefined, exited: false }));
          restoringWorkspaceRef.current = true;
          tabsApi.setTabs(restored);
          if (snap.layout) setLayout(snap.layout as Parameters<typeof setLayout>[0]);
          if (snap.activeLeafId) setActiveLeafId(snap.activeLeafId);
          notify(`Restored ${restored.length} tab(s) from the last session`);
        }
      } catch {
        /* no snapshot / not under Tauri — fresh start */
      }
    })();
    // Run once, once settings came off disk (key changes when loaded).
  }, [settingsLoaded, settingsLoadKey]); // eslint-disable-line react-hooks/exhaustive-deps

  // Persist the workspace snapshot (debounced) whenever tabs/layout change.
  useEffect(() => {
    if (!ui.restoreTabs) return;
    const h = window.setTimeout(() => {
      void setWorkspace({
        tabs: tabs.map(({ password: _password, ...rest }) => rest),
        layout,
        activeLeafId,
      }).catch(() => {});
    }, 800);
    return () => window.clearTimeout(h);
  }, [tabIdsKey, layout, activeLeafId, ui.restoreTabs]);

  // Save immediately when the window is about to close (beforeunload is
  // unreliable for async invokes, so the debounced path above is the main
  // mechanism; this flush is best-effort for quick open-and-quit flows).
  useEffect(() => {
    const onUnload = () => {
      if (!ui.restoreTabs) return;
      void setWorkspace({
        tabs: tabs.map(({ password: _password, ...rest }) => rest),
        layout,
        activeLeafId,
      }).catch(() => {});
    };
    window.addEventListener("beforeunload", onUnload);
    return () => window.removeEventListener("beforeunload", onUnload);
  }, [tabs, layout, activeLeafId, ui.restoreTabs]);

  /* ----------------------------- handlers ----------------------------- */

  const selectTab = useCallback(
    (id: string) => {
      const leafId = findLeafByTab(layout, id);
      if (leafId) {
        setActiveLeafId(leafId);
        // Selecting a tab whose pane is minimized promotes it to the maximized
        // pane (issue #79): the previously maximized pane shrinks back to the
        // minimum share instead of keeping the maximize flag.
        setZoom((z) => (z && z !== leafId ? leafId : z));
      }
      setPage("workspace");
    },
    [layout, setZoom],
  );

  const handleMoveTab = useCallback(
    (leafId: string, tabId: string) => {
      setLayout((t) => moveTabToLeaf(t, leafId, tabId));
      setActiveLeafId(leafId);
    },
    [setLayout],
  );

  const splitActive = useCallback(
    (dir: "row" | "col") => {
      split(activeLeafId, dir);
    },
    [split, activeLeafId],
  );

  /** Drop a tab onto a gutter: split the neighbor leaf and move the tab in. */
  const splitForTab = useCallback(
    (leafId: string, tabId: string, dir: "row" | "col") => {
      // splitLeaf replaces `leafId` with a split whose children get fresh ids,
      // so focus must come from the resulting tree, not the dropped-on leaf
      // (issue #31). Compute both state changes from the same snapshot so a
      // React state updater never performs the setActiveLeafId side effect.
      const splitNode = splitLeaf(layout, leafId, null, dir);
      const empty = collectLeaves(splitNode).find((l) => l.tabId === null);
      const next = empty ? moveTabToLeaf(splitNode, empty.id, tabId) : splitNode;
      const targetLeafId = findLeafByTab(next, tabId) ?? empty?.id ?? leafId;
      setLayout(next);
      setActiveLeafId(targetLeafId);
    },
    [layout, setLayout],
  );

  const handleClosePane = useCallback(
    (leafId: string) => {
      const leaf = collectLeaves(layout).find((l) => l.id === leafId);
      const tabId = leaf?.tabId ?? null;
      const nb = neighborLeaf(layout, leafId);
      if (tabId) closeTabKeepActive(tabId);
      closeLeafId(leafId);
      const next = nb && collectLeaves(layout).some((l) => l.id === nb) ? nb : "l1";
      setActiveLeafId(next);
    },
    [layout, closeTabKeepActive, closeLeafId],
  );

  /** Ctrl+W / tab ✕: close the tab; if it was in the active leaf, move focus. */
  const handleCloseTab = useCallback(
    (id: string) => {
      const wasActive = id === currentTabId;
      closeTab(id);
      if (wasActive) {
        const nb = neighborLeaf(layout, activeLeafId);
        if (nb) setActiveLeafId(nb);
      }
    },
    [closeTab, currentTabId, layout, activeLeafId],
  );

  const handleOpenTerminalFromCommander = useCallback(
    (ct: Tab) => {
      openTerminalFromSpec(ct.spec, ct.title.replace(/ · SFTP$/, ""), ct.target, ct.password);
      setPage("workspace");
    },
    [openTerminalFromSpec],
  );

  // When a tab is newly opened, focus its leaf once reconcile has placed it.
  // The tab-id effect records the new tab; the layout effect resolves its
  // leaf from the post-reconcile tree (a split assigns fresh leaf ids, so the
  // pre-reconcile layout would miss it — issue #111).
  const lastTabCount = useRef(tabs.length);
  const pendingFocusTabId = useRef<string | null>(null);
  useEffect(() => {
    if (restoringWorkspaceRef.current) {
      restoringWorkspaceRef.current = false;
      pendingFocusTabId.current = null;
    } else if (tabs.length > lastTabCount.current) {
      pendingFocusTabId.current = tabs[tabs.length - 1]?.id ?? null;
    }
    lastTabCount.current = tabs.length;
  }, [tabIdsKey]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => {
    const pending = pendingFocusTabId.current;
    if (!pending) return;
    const leafId = findLeafByTab(layout, pending);
    if (leafId) {
      setActiveLeafId(leafId);
      pendingFocusTabId.current = null;
    }
  }, [layout]);

  // open a session, showing the "no host configured" modal when needed.
  const openSessionChecked = useCallback(
    (node: SessionNode) => {
      const res = openSession(node);
      if (!res.ok && res.reason === "no-host") {
        setModal({
          kind: "info",
          title: "No host configured",
          message:
            `"${res.name}" has no Host/IP yet.\n\n` +
            `This entry came from the rebuilt tree placeholder. Set Host/IP in the ` +
            `Configuration panel, or import your real WinSSHTerm settings via ` +
            `File → Import connections…`,
        });
      } else if (res.ok) {
        setPage("workspace");
      }
    },
    [openSession],
  );

  const openCommanderChecked = useCallback(
    (node: SessionNode) => {
      const res = openCommander(node);
      if (res.ok) setPage("workspace");
    },
    [openCommander],
  );

  // Omarchy menu rows launch `nuxsshterm --session <path>` (issue #23). The
  // backend queues that path before the GUI starts; consume it once the tree is
  // loaded, select the session and open a terminal tab for it.
  const pendingSessionConsumed = useRef(false);
  useEffect(() => {
    if (pendingSessionConsumed.current || tree.length === 0) return;
    pendingSessionConsumed.current = true;
    void takePendingSession().then((key) => {
      if (!key) return;
      const path = findPathByKey(tree, key);
      const node = path ? getAt(tree, path) : null;
      if (!path || !node) {
        notify(`Session "${key}" from the menu no longer exists`, "error");
        return;
      }
      setSelectedPath(path);
      const res = openSession(node);
      if (res.ok) {
        setPage("workspace");
        notify(`Opened "${node.name}" from Omarchy menu`, "success");
      } else {
        notify(`Could not open "${node.name}" (${res.reason ?? "unknown error"})`, "error");
      }
    });
  }, [tree, setSelectedPath, openSession, notify]);

  /* ------------------------------ vault ------------------------------ */

  // On start, prompt to set up or unlock the vault (dismissable).
  useEffect(() => {
    if (vaultChecking) return;
    if (vaultStatus.unlocked) return;
    setModal(vaultStatus.initialized ? { kind: "vault-unlock" } : { kind: "vault-init" });
  }, [vaultChecking, vaultStatus.initialized, vaultStatus.unlocked]);

  // When the vault is unlocked, hydrate connection passwords from it.
  // A `cancelled` guard (same pattern as CommanderView's SFTP open) keeps a
  // still-pending hydration from re-applying secrets after the vault locks.
  useEffect(() => {
    if (!vaultStatus.unlocked || !treeLoaded) return;
    let cancelled = false;
    (async () => {
      try {
        const map = await vaultGetPasswords();
        if (cancelled) return;
        setTree((t) => applyPasswords(t, map));
        notify("Vault unlocked — passwords loaded");
      } catch (e) {
        if (cancelled) return;
        notify(`Failed to load vault passwords: ${String(e)}`, "error");
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [vaultStatus.unlocked, treeLoaded, vaultGetPasswords, setTree, notify]);

  // When the vault is locked, drop every password from the in-memory tree.
  useEffect(() => {
    if (vaultStatus.unlocked) return;
    setTree((t) => clearPasswords(t));
  }, [vaultStatus.unlocked, setTree]);

  // Persist password edits to the vault (only meaningful while unlocked).
  // Issue #32: vault entries are keyed by the node's name path, so a rename
  // (session or ancestor folder) must migrate affected entries — otherwise the
  // password is stranded under the pre-rename key and lost after lock/unlock.
  // Combined name+password patches must persist under the new key, so the
  // migration runs against the already-patched tree, then the explicit
  // password write lands under the new key.
  const handleUpdateNode = useCallback(
    (patch: Partial<SessionNode>) => {
      const nextTree = selectedPath ? updateAt(tree, selectedPath, patch) : tree;
      if (vaultStatus.unlocked && selectedPath) {
        const pairs = passwordKeyMigrations(tree, nextTree);
        if (patch.password !== undefined) {
          const key = pathKey(nextTree, selectedPath);
          const liveKeys = vaultKeys(nextTree);
          void vaultPutPassword(key, patch.password)
            .then(() => {
              // Drop stale pre-rename entries, except keys still in use
              // elsewhere in the tree (old key may equal another node's key).
              return Promise.all(
                pairs
                  .filter(([oldKey]) => oldKey !== key && !liveKeys.has(oldKey))
                  .map(([oldKey]) => vaultRemovePassword(oldKey).catch(() => {})),
              ).then(() => undefined);
            })
            .catch((e) => notify(`Vault save failed: ${String(e)}`, "error"));
        } else if (pairs.length > 0) {
          const liveKeys = vaultKeys(nextTree);
          void Promise.all(
            pairs.map(async ([oldKey, newKey]) => {
              const pw = await vaultGetPassword(oldKey).catch(() => undefined);
              if (pw === undefined || pw === null) return;
              await vaultPutPassword(newKey, pw);
              if (oldKey !== newKey && !liveKeys.has(oldKey)) {
                await vaultRemovePassword(oldKey).catch(() => {});
              }
            }),
          ).catch((e) => notify(`Vault migration failed: ${String(e)}`, "error"));
        }
      }
      updateNode(patch);
    },
    [
      vaultStatus.unlocked,
      selectedPath,
      tree,
      updateNode,
      notify,
      vaultGetPassword,
      vaultPutPassword,
      vaultRemovePassword,
    ],
  );

  // Drag and drop in the Connections sidebar (issue #79): re-file a session
  // or folder under another folder (or the tree root). moveAt keeps node
  // references, so vault entries are migrated by comparing reference→key
  // maps before/after — the same name-path rules as renames (issue #32).
  const handleMoveSession = useCallback(
    (from: number[], to: number[], into: boolean) => {
      const node = getAt(tree, from);
      if (!node) return;
      // Drop on a folder = move into it (appended last); drop on a session =
      // insert directly after it; drop on the tree root (empty `to`) = move to
      // the top level. Dropping an entry into itself or its own subtree is
      // still rejected.
      const invalid =
        into
          ? pathIsWithin(to, from)
          : to.length > 0 && (pathIsWithin(to, from) || pathIsWithin(to.slice(0, -1), from));
      if (invalid) {
        notify("Cannot move an entry into itself or its own subfolder", "error");
        return;
      }
      const before = vaultStatus.unlocked ? connectionRefKeys(tree) : null;
      const nextTree = into ? moveAt(tree, from, to) : moveBeside(tree, from, to);
      if (nextTree === tree) return;
      if (before) {
        const after = connectionRefKeys(nextTree);
        const pairs: Array<[string, string]> = [];
        for (const [ref, oldKey] of before) {
          const newKey = after.get(ref);
          if (newKey && newKey !== oldKey) pairs.push([oldKey, newKey]);
        }
        if (pairs.length > 0) {
          const liveKeys = vaultKeys(nextTree);
          void Promise.all(
            pairs.map(async ([oldKey, newKey]) => {
              const pw = await vaultGetPassword(oldKey).catch(() => undefined);
              if (pw === undefined || pw === null) return;
              await vaultPutPassword(newKey, pw);
              if (!liveKeys.has(oldKey)) await vaultRemovePassword(oldKey).catch(() => {});
            }),
          ).catch((e) => notify(`Vault migration failed: ${String(e)}`, "error"));
        }
      }
      setTree(nextTree);
      const newPath = findPathByRef(nextTree, node);
      if (newPath) setSelectedPath(newPath);
      // Name the destination so the move is visibly confirmed even when the
      // tree doesn't scroll the change into view.
      const parentPath = (newPath ?? []).slice(0, -1);
      const dest = parentPath.length === 0 ? "the top level" : `"${getAt(nextTree, parentPath)?.name ?? "?"}"`;
      notify(`Moved "${node.name}" to ${dest}`);
    },
    [tree, setTree, notify, vaultStatus.unlocked, vaultGetPassword, vaultPutPassword, vaultRemovePassword],
  );

  /**
   * A pane was clicked: focus it; while a pane is maximized this also moves
   * the maximize to the clicked pane, so the previously maximized pane
   * shrinks back to the minimum share (issue #79).
   */
  const activateLeaf = useCallback(
    (leafId: string, tabId: string | null) => {
      setActiveLeafId(leafId);
      // Align the tab strip with the focused pane (tmux/i3-style click focus).
      if (tabId) setActiveTab(tabId);
      setZoom((z) => (z && z !== leafId ? leafId : z));
    },
    [setZoom, setActiveTab],
  );

  /** A session from the sidebar was dropped onto a pane: open it there (issue #79). */
  const dropSessionInPane = useCallback(
    (leafId: string, sessionPath: number[]) => {
      const node = getAt(tree, sessionPath);
      if (!node) return;
      if (node.type === "Container") {
        notify("Drop a connection, not a folder, onto a pane", "error");
        return;
      }
      const res = openSession(node);
      if (!res.ok) return;
      // Batched with the reconcile below: the new tab prefers the (now
      // active) dropped-on leaf, and that leaf takes the work area focus.
      setActiveLeafId(leafId);
      setPage("workspace");
    },
    [tree, openSession, notify],
  );

  // Deleting a session (or a folder containing sessions) must also drop its
  // vault entries, otherwise the orphaned credentials are silently inherited
  // by any later session that lands on the same name path (issue #38). Compare
  // the key sets before/after removal so a key still used elsewhere in the
  // tree is never deleted, and skip cleanup while the vault is locked.
  const handleDeleteSelected = useCallback(() => {
    if (!selectedPath || !getAt(tree, selectedPath)) return;
    if (vaultStatus.unlocked) {
      const before = vaultKeys(tree);
      const after = vaultKeys(removeAt(tree, selectedPath));
      const orphaned = [...before].filter((key) => !after.has(key));
      if (orphaned.length > 0) {
        void Promise.all(
          orphaned.map((key) =>
            vaultRemovePassword(key).catch((e) =>
              notify(`Vault cleanup failed for "${key}": ${String(e)}`, "error"),
            ),
          ),
        );
      }
    }
    deleteSelected();
  }, [
    selectedPath,
    tree,
    vaultStatus.unlocked,
    vaultRemovePassword,
    deleteSelected,
    notify,
  ]);

  // Auto-lock the encrypted vault after a period of inactivity while unlocked.
  useEffect(() => {
    const minutes = ui.vaultAutoLockMinutes;
    if (!vaultStatus.unlocked || !minutes || minutes <= 0) return;

    let timer: number | null = null;
    const ms = minutes * 60_000;
    const arm = () => {
      if (timer !== null) window.clearTimeout(timer);
      timer = window.setTimeout(() => {
        void vaultLock()
          .then(() => notify("Vault auto-locked due to inactivity"))
          .catch((e) => notify(`Auto-lock failed: ${String(e)}`, "error"));
      }, ms);
    };

    const events: Array<keyof WindowEventMap> = [
      "mousemove",
      "mousedown",
      "keydown",
      "touchstart",
      "scroll",
    ];
    const onActivity = () => arm();
    for (const ev of events) window.addEventListener(ev, onActivity, { passive: true });
    arm();

    return () => {
      if (timer !== null) window.clearTimeout(timer);
      for (const ev of events) window.removeEventListener(ev, onActivity);
    };
  }, [vaultStatus.unlocked, ui.vaultAutoLockMinutes, vaultLock, notify]);

  // Settings import is the Phase 2 wizard: preview → map → merge/save.
  const handleImportSessions = useCallback(
    (nodes: SessionNode[], summary: { count: number; format: string; warnings: string[]; merge: boolean }) => {
      setTree((t) => (summary.merge ? [...t, ...nodes] : nodes));
      setSelectedPath(null);
      setModal(null);
      notify(
        `Imported ${summary.count} session(s) from ${summary.format}` +
          (summary.merge ? " — appended to the tree" : " — replaced the tree"),
      );
      for (const w of summary.warnings.slice(0, 4)) {
        notify(w, "error");
      }
    },
    [setTree, notify],
  );

  const handleExport = useCallback(
    async (path: string) => {
      const res = await runExport(path);
      if (res.ok) {
        setModal({
          kind: "info",
          title: "Export complete",
          message: `Wrote WinSSHTerm-format connections.xml to:\n${res.path}`,
        });
      } else {
        setModal({ kind: "info", title: "Export failed", message: res.error ?? "Unknown error" });
      }
    },
    [runExport],
  );

  const handleVaultSubmit = useCallback(
    (kind: VaultModalKind, master: string) => {
      if (kind === "vault-init") {
        void vaultInit(master)
          .then(() => {
            setModal(null);
            notify("Vault created and unlocked");
          })
          .catch((e) => notify(`Vault setup failed: ${String(e)}`, "error"));
      } else if (kind === "vault-unlock") {
        void vaultUnlock(master)
          .then(() => {
            setModal(null);
            notify("Vault unlocked");
          })
          .catch((e) => notify(`Unlock failed: ${String(e)}`, "error"));
      } else {
        void vaultReset()
          .then(() => {
            setModal(null);
            notify("Vault reset — stored passwords cleared");
          })
          .catch((e) => notify(`Reset failed: ${String(e)}`, "error"));
      }
    },
    [vaultInit, vaultUnlock, vaultReset, notify],
  );

  /* -------------------------------- menus ------------------------------- */

  const menus = useMemo(
    () =>
      buildMenus({
        selected,
        activeTabId: currentTabId,
        currentKind: currentTab?.kind ?? null,
        onNewLocalShell: () => {
          openLocalShell();
          setPage("workspace");
        },
        onNewSession: () =>
          addSession(false, {
            forwardAgent: ui.defaultForwardAgent,
            privateKey: ui.defaultPrivateKey,
          }),
        onNewFolder: () => addSession(true),
        onImport: () => setModal({ kind: "import-sessions" }),
        onExport: () =>
          setModal({
            kind: "path",
            action: "export",
            title: "Export connections in WinSSHTerm format",
            value: `${configDir}/connections-export.xml`,
          }),
        onOpenConfigFolder: openConfigFolder,
        onLockVault: () => {
          void vaultLock()
            .then(() => notify("Vault locked"))
            .catch((e) => notify(`Lock failed: ${String(e)}`, "error"));
        },
        vaultUnlocked: vaultStatus.unlocked,
        onCopy: () => notify("Copy: no active terminal selection"),
        onPaste: () => void pasteIntoActive(),
        onToggleConfig: () => patchUi({ showConfig: !ui.showConfig }),
        onSplitActive: splitActive,
        onWorkspace: () => setPage("workspace"),
        onSettings: () => setPage((p) => (p === "settings" ? "workspace" : "settings")),
        onConnect: () => {
          if (selected) openSessionChecked(selected);
        },
        onDuplicate: duplicateSelected,
        onDisconnect: () => {
          if (currentTabId) handleCloseTab(currentTabId);
        },
        onOpenSftp: () => {
          if (selected) openCommanderChecked(selected);
        },
        onKeyManager: () => setModal({ kind: "key-manager" }),
        onMasterPassword: () => {
          if (vaultStatus.unlocked) {
            setModal({
              kind: "info",
              title: "Vault",
              message:
                "The vault is unlocked. Use File → Lock vault to drop the in-memory key and " +
                "clear session passwords from the UI.",
            });
          } else {
            setModal(vaultStatus.initialized ? { kind: "vault-unlock" } : { kind: "vault-init" });
          }
        },
        onShortcuts: () => setModal({ kind: "shortcuts" }),
        onDocs: () =>
          setModal({
            kind: "info",
            title: "Documentation",
            message:
              "Project documentation is available in the repository:\n\n" +
              "• docs/ARCHITECTURE.md — system architecture and roadmap\n" +
              "• docs/UI-SPEC.md — UI behavior and historical parity notes\n" +
              "• docs/README.md — documentation index\n\n" +
              "Open the project folder or config/docs location in your editor to view them.",
          }),
        onAbout: () =>
          setModal({
            kind: "info",
            title: "About NuxSSHTerm",
            message:
              `NuxSSHTerm — v${appVersionText || "dev"}.\n\n` +
              "A native Linux reimplementation of WinSSHTerm (no Wine).\n" +
              "Sessions via system OpenSSH over a PTY; UI modelled on WinSSHTerm 2.43.x.\n" +
              "Modernized chrome: tileable panes, draggable tabs, persisted appearance settings.",
          }),
      }),
    [
      selected,
      appVersionText,
      currentTabId,
      currentTab?.kind,
      openLocalShell,
      addSession,
      duplicateSelected,
      configDir,
      openConfigFolder,
      vaultStatus.unlocked,
      vaultStatus.initialized,
      vaultLock,
      pasteIntoActive,
      ui.showConfig,
      patchUi,
      splitActive,
      openSessionChecked,
      handleCloseTab,
      openCommanderChecked,
      notify,
    ],
  );

  /* ---------------------------- keyboard ---------------------------- */

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return; // commander keys (Ctrl+T etc.) handled locally
      if (e.ctrlKey && e.key.toLowerCase() === "t") {
        e.preventDefault();
        openLocalShell();
        setPage("workspace");
      } else if (e.ctrlKey && e.key.toLowerCase() === "w" && currentTabId) {
        e.preventDefault();
        handleCloseTab(currentTabId);
      } else if (e.ctrlKey && e.key === ",") {
        e.preventDefault();
        setPage((p) => (p === "settings" ? "workspace" : "settings"));
      } else if (e.shiftKey && e.ctrlKey && e.key.toLowerCase() === "m") {
        // Maximize/restore the active pane (issue #18).
        e.preventDefault();
        if (zoomedLeafId) unzoom();
        else if (activeLeafId) toggleZoom(activeLeafId);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [openLocalShell, currentTabId, handleCloseTab, zoomedLeafId, activeLeafId, toggleZoom, unzoom]);

  /* ------------------------------ render ---------------------------- */

  const treeCb: TreeCallbacks = {
    onSelect: (path) => setSelectedPath(path),
    onToggle: toggleNode,
    onToggleFavorite: toggleFavorite,
    onMoveSession: handleMoveSession,
    onOpen: (path) => {
      const n = getAt(tree, path);
      if (n) openSessionChecked(n);
    },
    onContextMenu: (e, path) => {
      e.preventDefault();
      setSelectedPath(path);
      setCtx({ x: e.clientX, y: e.clientY, path });
    },
  };

  const ctxNode = ctx ? getAt(tree, ctx.path) : null;

  const accent = normalizeHexColor(ui.accentColor);
  const appStyle = {
    fontSize: `${Math.round(14 * ui.fontScale)}px`,
    "--accent": accent,
    "--accent-soft": accentSoftFromHex(accent),
  } as CSSProperties;

  return (
    <div
      className={`app density-${ui.density}`}
      style={appStyle}
      onMouseDown={() => {
        setCtx(null);
        setTabCtx(null);
      }}
    >
      <MenuBar menus={menus} page={page} />

      {/* Every live tab view mounts exactly once, here. Each TabContent owns
          a stable per-tab container div that is parked inside the stage and
          imperatively moved into the active pane slot — see TabContent.tsx. */}
      <div className="content-stage" aria-hidden={page === "settings"}>
        {tabs.map((t) => (
          <TabContent
            key={t.id}
            tab={t}
            slot={slotForTabId[t.id] ?? null}
            active={t.id === currentTabId && page === "workspace"}
            term={ui.terminal}
            transfer={ui.transfer}
            onToast={notify}
            onOpenTerminal={handleOpenTerminalFromCommander}
            onExit={markExited}
          />
        ))}
      </div>

      {page === "settings" ? (
        <SettingsPage
          ui={ui}
          onPatch={patchUi}
          onPatchTerminal={updateTerminal}
          onPatchTransfer={updateTransfer}
          onPatchSidebar={updateSidebar}
          onPatchAuth={updateAuth}
          onSave={() => void saveSettings()}
          onBack={() => setPage("workspace")}
        />
      ) : (
        <div className="workspace">
          <div
            ref={railElRef}
            className={`rail${railExpanded ? " expanded" : ""}${railResizing ? " resizing" : ""}`}
            style={{ width: railExpanded ? sidebar.width : undefined, "--rail-expanded-width": `${sidebar.width}px` } as React.CSSProperties}
            onMouseEnter={onRailEnter}
            onMouseLeave={onRailLeave}
          >
            <div className="rail-inner">
              <div className="rail-collapsed-icons">
                <div className="rail-icon active" title="Connections">
                  <Icon name="server" size={17} />
                </div>
                {ui.showConfig && (
                  <button
                    className="rail-icon"
                    title="Open configuration (Ctrl + ,)"
                    onClick={() => setPage("settings")}
                  >
                    <Icon name="settings" size={17} />
                  </button>
                )}
              </div>
              <div className="rail-content">
                <div className="rail-head">
                  <div className="rail-title">
                    <Icon name="server" size={14} /> Connections
                  </div>
                  <div className="pane-tools">
                    <button className="icon-btn" title="Collapse all" onClick={() => expandAll(false)}>
                      <Icon name="chev" size={13} />
                    </button>
                    <button className="icon-btn" title="Expand all" onClick={() => expandAll(true)}>
                      <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden style={{ transform: "rotate(180deg)" }}>
                        <path d="M6 9l6 6 6-6" />
                      </svg>
                    </button>
                  </div>
                </div>
                <SessionTree tree={tree} selectedPath={selectedPath} cb={treeCb} />
                <div className="rail-actions">
                  <button
                    className="btn primary"
                    disabled={!selected || selected.type === "Container"}
                    onClick={() => selected && openSessionChecked(selected)}
                  >
                    <Icon name="terminal" size={13} /> Connect
                  </button>
                  <button
                    className="btn"
                    disabled={!selected || selected.type === "Container"}
                    onClick={() => selected && openCommanderChecked(selected)}
                  >
                    <Icon name="transfer" size={13} /> SFTP
                  </button>
                </div>
                {ui.showConfig && (
                  <div className="config-block">
                    <div className="config-head">
                      <Icon name="settings" size={13} /> Configuration
                    </div>
                    <ConfigPanel
                      node={selected}
                      onChange={handleUpdateNode}
                      vaultUnlocked={vaultStatus.unlocked}
                    />
                  </div>
                )}
              </div>
            </div>
          </div>

          {railExpanded && (
            <div
              className="rail-resize-handle"
              title="Drag to resize sidebar"
              onMouseDown={startRailResize}
            />
          )}

          <main className="work" aria-label="Terminal work area">
            <TabStrip
              tabs={tabs}
              activeId={currentTabId}
              onSelect={selectTab}
              onClose={handleCloseTab}
              onNewLocal={() => {
                openLocalShell();
              }}
              onReorder={reorderTabs}
              onContextMenu={(e, id) => {
                e.preventDefault();
                setCtx(null);
                setTabCtx({ x: e.clientX, y: e.clientY, id });
              }}
            />
            <WorkArea
              node={layout}
              tabs={tabs}
              activeLeafId={activeLeafId}
              zoomedLeafId={hasLeaf(layout, zoomedLeafId ?? "") ? zoomedLeafId : null}
              minPaneSize={ui.minPaneSize}
              minimizedPaneSize={ui.minimizedPaneSize}
              onSplit={(leafId, dir) => {
                split(leafId, dir);
                setActiveLeafId(leafId);
              }}
              onClosePane={handleClosePane}
              onMoveTab={handleMoveTab}
              onSplitForTab={splitForTab}
              onResize={resize}
              onSlot={onSlot}
              onNewShell={openLocalShell}
              onToggleZoom={toggleZoom}
              onActivateLeaf={activateLeaf}
              onDropSession={dropSessionInPane}
            />
          </main>
        </div>
      )}

      <StatusBar
        tab={currentTab}
        configDir={configDir}
        sessionCount={connCount}
        notice={notice}
        vault={vaultStatus.initialized ? (vaultStatus.unlocked ? "unlocked" : "locked") : "unset"}
      />

      {ctx && ctxNode && ctx.path[0] >= 0 && (
        <div className="menu-pop ctx" style={{ left: ctx.x, top: ctx.y }} onMouseDown={(e) => e.stopPropagation()}>
          {ctxNode.type === "Connection" && (
            <>
              <div className="menu-item" onClick={() => { setCtx(null); openSessionChecked(ctxNode); }}>
                <span>Connect</span>
              </div>
              <div className="menu-item" onClick={() => { setCtx(null); openCommanderChecked(ctxNode); }}>
                <span>Copy Files</span>
                <span className="hint">SFTP</span>
              </div>
              <div className="menu-item" onClick={() => { setCtx(null); toggleFavorite(ctx.path); }}>
                <span>{ctxNode.favorite ? "Remove favorite" : "Add to favorites"}</span>
              </div>
              <div className="menu-sep" />
            </>
          )}
          {ctxNode.type === "Container" && (
            <>
              <div
                className="menu-item"
                onClick={() => {
                  setCtx(null);
                  addSession(false, {
                    forwardAgent: ui.defaultForwardAgent,
                    privateKey: ui.defaultPrivateKey,
                  });
                }}
              >
                <span>New session here</span>
              </div>
              <div className="menu-item" onClick={() => { setCtx(null); addSession(true); }}>
                <span>New folder here</span>
              </div>
              <div className="menu-sep" />
            </>
          )}
          <div className="menu-item" onClick={() => { setCtx(null); duplicateSelected(); }}>
            <span>Duplicate</span>
          </div>
          <div className="menu-item" onClick={() => { setCtx(null); handleDeleteSelected(); }}>
            <span>Delete</span>
          </div>
          <div className="menu-sep" />
          <div
            className="menu-item"
            onClick={() => {
              const p = ctx.path.slice(0, -1);
              setCtx(null);
              setTree((t) => {
                const node = emptyNode("New session", "Connection");
                node.forward_agent = ui.defaultForwardAgent;
                node.private_key = ui.defaultPrivateKey;
                return insertAt(t, p, node);
              });
            }}
          >
            <span>Add sibling session</span>
          </div>
        </div>
      )}

      {tabCtx && (
        <div
          className="menu-pop ctx"
          style={{ left: tabCtx.x, top: tabCtx.y }}
          onMouseDown={(e) => e.stopPropagation()}
        >
          <div className="menu-item" onClick={() => { setTabCtx(null); handleCloseTab(tabCtx.id); }}>
            <span>Close</span>
            <span className="hint">Ctrl+W</span>
          </div>
          <div className="menu-item" onClick={() => { setTabCtx(null); closeOthers(tabCtx.id); }}>
            <span>Close Others</span>
          </div>
          <div className="menu-item" onClick={() => { setTabCtx(null); closeAllTabs(); }}>
            <span>Close All</span>
          </div>
          <div className="menu-sep" />
          <div className="menu-item" onClick={() => { setTabCtx(null); openLocalShell(); }}>
            <span>New local shell</span>
          </div>
        </div>
      )}

      {modal && modal.kind === "path" && (
        <div className="modal-backdrop" onMouseDown={() => setModal(null)}>
          <div className="modal" onMouseDown={(e) => e.stopPropagation()}>
            <div className="modal-head">
              <h3>{modal.title}</h3>
              <button className="icon-btn" aria-label="Close" onClick={() => setModal(null)}>
                <Icon name="close" size={14} />
              </button>
            </div>
            <div className="modal-body">
              <input
                type="text"
                autoFocus
                value={modal.value}
                onChange={(e) => setModal({ ...modal, value: e.target.value })}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    const v = modal.value;
                    setModal(null);
                    void handleExport(v);
                  }
                }}
              />
              <p className="muted" style={{ marginBottom: 0 }}>
                Path on this machine. The export is written in the WinSSHTerm
                <span className="mono">connections.xml</span> format.
              </p>
            </div>
            <div className="modal-actions">
              <button className="btn" onClick={() => setModal(null)}>Cancel</button>
              <button
                className="btn primary"
                onClick={() => {
                  const v = modal.value;
                  setModal(null);
                  void handleExport(v);
                }}
              >
                Export
              </button>
            </div>
          </div>
        </div>
      )}

      {modal && modal.kind === "import-sessions" && (
        <ImportWizard
          initialPath=""
          vaultUnlocked={vaultStatus.unlocked}
          onClose={() => setModal(null)}
          onImport={handleImportSessions}
        />
      )}

      {modal && modal.kind === "key-manager" && (
        <KeyManagerModal onClose={() => setModal(null)} notify={notify} />
      )}

      {modal && modal.kind === "info" && (
        <div className="modal-backdrop" onMouseDown={() => setModal(null)}>
          <div className="modal" onMouseDown={(e) => e.stopPropagation()}>
            <div className="modal-head">
              <h3>{modal.title}</h3>
              <button className="icon-btn" aria-label="Close" onClick={() => setModal(null)}>
                <Icon name="close" size={14} />
              </button>
            </div>
            <div className="modal-body">
              <pre style={{ margin: 0, whiteSpace: "pre-wrap", font: "inherit" }}>{modal.message}</pre>
            </div>
            <div className="modal-actions">
              <button className="btn primary" onClick={() => setModal(null)}>OK</button>
            </div>
          </div>
        </div>
      )}

      {modal && modal.kind === "shortcuts" && (
        <div className="modal-backdrop" onMouseDown={() => setModal(null)}>
          <div className="modal" onMouseDown={(e) => e.stopPropagation()}>
            <div className="modal-head">
              <h3>Keyboard Shortcuts</h3>
              <button className="icon-btn" aria-label="Close" onClick={() => setModal(null)}>
                <Icon name="close" size={14} />
              </button>
            </div>
            <div className="modal-body">
              <div className="kvs">
                {SHORTCUTS.map(([k, v]) => (
                  <div key={k}>
                    <span className="mono">{k}</span>
                    <span className="muted">{v}</span>
                  </div>
                ))}
              </div>
            </div>
            <div className="modal-actions">
              <button className="btn primary" onClick={() => setModal(null)}>Close</button>
            </div>
          </div>
        </div>
      )}

      {modal &&
        (modal.kind === "vault-init" ||
          modal.kind === "vault-unlock" ||
          modal.kind === "vault-reset") && (
          <VaultModal
            kind={modal.kind}
            onClose={() => setModal(null)}
            onSubmit={(master) => handleVaultSubmit(modal.kind, master)}
            onForgot={
              modal.kind === "vault-unlock" ? () => setModal({ kind: "vault-reset" }) : undefined
            }
          />
        )}

      <ToastStack toasts={toasts} onDismiss={dismiss} />
    </div>
  );
}
