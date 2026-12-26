import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { exportConnectionsFile, getConfigDir, importConnectionsFile, loadTree, saveTree } from "../api";
import { emptyNode, type SessionNode } from "../types";
import { countConnections, getAt, insertAt, mapAll, removeAt, updateAt } from "../lib/tree";

export interface ImportResult {
  ok: boolean;
  count?: number;
  path?: string;
  error?: string;
}

export interface ExportResult {
  ok: boolean;
  path?: string;
  error?: string;
}

/**
 * Owns the session tree, selection, config-dir discovery, and the debounced
 * persistence. `notify` is called for status/error messages (wired to toasts).
 */
export function useSessionTree(notify: (msg: string, kind?: "info" | "success" | "error") => void) {
  const [tree, setTree] = useState<SessionNode[]>([]);
  const [selectedPath, setSelectedPath] = useState<number[] | null>(null);
  const [configDir, setConfigDir] = useState("");
  const treeLoaded = useRef(false);
  const [treeReady, setTreeReady] = useState(false);

  // initial load
  useEffect(() => {
    (async () => {
      try {
        const [t, dir] = await Promise.all([loadTree(), getConfigDir()]);
        setTree(t);
        setConfigDir(dir);
        treeLoaded.current = true;
        setTreeReady(true);
        notify(`Loaded ${t.length} top-level entries`);
      } catch (e) {
        notify(`Load failed: ${String(e)}`, "error");
      }
    })();
  }, [notify]);

  // persist (skip the initial load round-trip)
  useEffect(() => {
    if (!treeLoaded.current) return;
    const h = window.setTimeout(() => {
      void saveTree(tree).catch((e) => notify(`Save failed: ${String(e)}`, "error"));
    }, 400);
    return () => window.clearTimeout(h);
  }, [tree, notify]);

  const selected = useMemo(
    () => (selectedPath ? getAt(tree, selectedPath) : null),
    [tree, selectedPath],
  );

  const connCount = useMemo(() => countConnections(tree), [tree]);

  // Mutations before the initial load resolves would be applied to the empty
  // placeholder tree and then silently replaced by the loaded tree, so they
  // are refused until `treeReady` flips. (issue #119)
  const refuseEarly = useCallback(() => {
    if (treeReady) return false;
    notify("Connections are still loading — try again in a moment", "info");
    return true;
  }, [treeReady, notify]);

  const updateNode = useCallback(
    (patch: Partial<SessionNode>) => {
      if (refuseEarly() || !selectedPath) return;
      setTree((t) => updateAt(t, selectedPath, patch));
    },
    [selectedPath, refuseEarly],
  );

  const toggleNode = useCallback((path: number[]) => {
    if (refuseEarly()) return;
    setTree((t) => {
      const n = getAt(t, path);
      if (n?.type === "Container") return updateAt(t, path, { expanded: !n.expanded });
      return t;
    });
  }, [refuseEarly]);

  const addSession = useCallback(
    (asContainer: boolean, defaults?: { forwardAgent?: boolean; privateKey?: string }) => {
      if (refuseEarly()) return;
      const parentPath = selectedPath && selected?.type === "Container" ? selectedPath : [];
      const node = emptyNode(
        asContainer ? "New folder" : "New session",
        asContainer ? "Container" : "Connection",
      );
      if (!asContainer && defaults) {
        node.forward_agent = defaults.forwardAgent === true;
        if (defaults.privateKey) node.private_key = defaults.privateKey;
      }
      setTree((t) => insertAt(t, parentPath, node));
      notify(asContainer ? "Folder added" : "Session added");
    },
    [selected, selectedPath, notify, refuseEarly],
  );

  const duplicateSelected = useCallback(() => {
    if (refuseEarly() || !selectedPath) return;
    const node = getAt(tree, selectedPath);
    if (!node) return;
    const copy: SessionNode = JSON.parse(JSON.stringify(node));
    copy.name = `${node.name} (copy)`;
    const parentPath = selectedPath.slice(0, -1);
    setTree((t) => insertAt(t, parentPath, copy));
    notify(`Duplicated "${node.name}"`);
  }, [selectedPath, tree, notify, refuseEarly]);

  const deleteSelected = useCallback(() => {
    if (refuseEarly() || !selectedPath) return;
    const node = getAt(tree, selectedPath);
    if (!node) return;
    setTree((t) => removeAt(t, selectedPath));
    setSelectedPath(null);
    notify(`Deleted "${node.name}"`);
  }, [selectedPath, tree, notify, refuseEarly]);

  const toggleFavorite = useCallback((path: number[]) => {
    if (refuseEarly()) return;
    setTree((t) => {
      const n = getAt(t, path);
      if (n?.type === "Connection") return updateAt(t, path, { favorite: !n.favorite });
      return t;
    });
  }, [refuseEarly]);

  const expandAll = useCallback(
    (expanded: boolean) => {
      if (refuseEarly()) return;
      setTree((t) => mapAll(t, (n) => (n.type === "Container" ? { ...n, expanded } : n)));
    },
    [refuseEarly],
  );

  const runImport = useCallback(
    async (path: string): Promise<ImportResult> => {
      if (refuseEarly()) return { ok: false, error: "Connections are still loading" };
      try {
        const imported = await importConnectionsFile(path);
        setTree(imported);
        setSelectedPath(null);
        notify(`Imported ${imported.length} top-level entries from settings`);
        return { ok: true, count: imported.length, path };
      } catch (e) {
        notify(`Import failed: ${String(e)}`, "error");
        return { ok: false, error: String(e) };
      }
    },
    [notify, refuseEarly],
  );

  const runExport = useCallback(
    async (path: string): Promise<ExportResult> => {
      if (refuseEarly()) return { ok: false, error: "Connections are still loading" };
      try {
        await exportConnectionsFile(path, tree);
        notify(`Exported connections to ${path}`);
        return { ok: true, path };
      } catch (e) {
        notify(`Export failed: ${String(e)}`, "error");
        return { ok: false, error: String(e) };
      }
    },
    [tree, notify, refuseEarly],
  );

  return {
    tree,
    treeLoaded: treeReady,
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
    runImport,
    runExport,
  };
}