import { useState } from "react";
import type { SessionNode } from "../types";
import { DND_SESSION } from "../lib/dnd";

function FolderIcon({ open }: { open: boolean }) {
  return (
    <svg width="14" height="14" viewBox="0 0 16 16" aria-hidden>
      <path
        d="M1.5 3.5h4l1.2 1.5h7.8v7.5a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1z"
        fill={open ? "#f0c14b" : "#f5d98b"}
        stroke="#b58b2a"
        strokeWidth="0.8"
      />
      {open && <path d="M1.5 12.5l1.6-5h12l-1.7 5z" fill="#ffe9a8" stroke="#b58b2a" strokeWidth="0.8" />}
    </svg>
  );
}

function HostIcon({ resolved }: { resolved: boolean }) {
  return (
    <svg width="14" height="14" viewBox="0 0 16 16" aria-hidden>
      <rect x="1.5" y="2.5" width="13" height="8.5" rx="1" fill={resolved ? "#dbe6f2" : "#efefef"} stroke="#7d8b9a" strokeWidth="0.9" />
      <rect x="2.6" y="3.6" width="11.8" height="6.3" fill={resolved ? "#2f4f6f" : "#cfcfcf"} />
      <path d="M6 13.2h4l1 1.6H5z" fill="#9aa7b4" stroke="#7d8b9a" strokeWidth="0.7" />
      <path d="M8 11.2v2" stroke="#7d8b9a" strokeWidth="1" />
    </svg>
  );
}

export interface TreeCallbacks {
  onSelect: (path: number[]) => void;
  onToggle: (path: number[]) => void;
  onOpen: (path: number[]) => void;
  onContextMenu: (e: React.MouseEvent, path: number[]) => void;
  /** Toggle the favorite/pinned flag of a connection (issue #24). */
  onToggleFavorite: (path: number[]) => void;
  /**
   * Drag and drop (issue #79): move the node at `from` — dropped onto the
   * row at `to`. `into` is true for folder rows (file inside it) and false
   * for connection rows / the tree root (file as a sibling there).
   */
  onMoveSession: (from: number[], to: number[], into: boolean) => void;
}

function Row({
  node,
  path,
  depth,
  selectedKey,
  cb,
}: {
  node: SessionNode;
  path: number[];
  depth: number;
  selectedKey: string | null;
  cb: TreeCallbacks;
}) {
  const key = path.join(".");
  const isContainer = node.type === "Container";
  const resolved = isContainer || node.hostname !== "";
  const selected = selectedKey === key;
  const [dropHint, setDropHint] = useState(false);
  const isDragging = (e: React.DragEvent) => e.dataTransfer.types.includes(DND_SESSION);

  return (
    <>
      <div
        className={`tree-row${selected ? " selected" : ""}${dropHint ? " drop-into" : ""}`}
        style={{ paddingLeft: 4 + depth * 14 }}
        draggable
        onDragStart={(e) => {
          e.dataTransfer.setData(DND_SESSION, key);
          e.dataTransfer.effectAllowed = "move";
        }}
        onDragEnd={() => setDropHint(false)}
        onMouseDown={() => cb.onSelect(path)}
        onDoubleClick={() => (isContainer ? cb.onToggle(path) : cb.onOpen(path))}
        onContextMenu={(e) => cb.onContextMenu(e, path)}
        onDragOver={(e) => {
          if (!isDragging(e)) return;
          e.preventDefault();
          e.stopPropagation();
          setDropHint(true);
        }}
        onDragLeave={() => setDropHint(false)}
        onDrop={(e) => {
          setDropHint(false);
          const fromKey = e.dataTransfer.getData(DND_SESSION);
          if (!fromKey || fromKey === key) return;
          e.preventDefault();
          e.stopPropagation();
          // Folders take the dropped node inside; connections re-file it as a
          // sibling in the connection's parent folder.
          cb.onMoveSession(
            fromKey.split(".").map((n) => Number.parseInt(n, 10)),
            path,
            isContainer,
          );
        }}
        title={
          isContainer
            ? node.name
            : `${node.name} — ${node.username || "?"}@${node.hostname || "unresolved"}:${node.port || "22"}`
        }
      >
        <span
          className={`caret${isContainer ? "" : " spacer"}`}
          onMouseDown={(e) => {
            e.stopPropagation();
            if (isContainer) cb.onToggle(path);
          }}
        >
          {isContainer ? (node.expanded ? "▼" : "▶") : ""}
        </span>
        <span className="ico">{isContainer ? <FolderIcon open={node.expanded} /> : <HostIcon resolved={resolved} />}</span>
        <span className={`label${resolved ? "" : " unresolved"}`}>{node.name}</span>
        {!isContainer && (
          <button
            className={`fav-btn${node.favorite ? " on" : ""}`}
            title={node.favorite ? "Unfavorite" : "Mark as favorite"}
            aria-label={node.favorite ? "Unfavorite" : "Mark as favorite"}
            onMouseDown={(e) => {
              e.stopPropagation();
              cb.onToggleFavorite(path);
            }}
            onClick={(e) => e.stopPropagation()}
          >
            {node.favorite ? "★" : "☆"}
          </button>
        )}
      </div>
      {isContainer &&
        node.expanded &&
        node.children.map((c, i) => (
          <Row key={i} node={c} path={[...path, i]} depth={depth + 1} selectedKey={selectedKey} cb={cb} />
        ))}
    </>
  );
}

export function SessionTree({
  tree,
  selectedPath,
  cb,
}: {
  tree: SessionNode[];
  selectedPath: number[] | null;
  cb: TreeCallbacks;
}) {
  const selectedKey = selectedPath ? selectedPath.join(".") : null;
  const [rootHint, setRootHint] = useState(false);
  return (
    <div
      className={`tree${rootHint ? " drop-into" : ""}`}
      onDragOver={(e) => {
        if (!e.dataTransfer.types.includes(DND_SESSION)) return;
        // Only claim the drop when the pointer is on empty tree background,
        // not over a row (rows stopPropagation on their own dragover).
        if ((e.target as HTMLElement).closest(".tree-row")) return;
        e.preventDefault();
        setRootHint(true);
      }}
      onDragLeave={() => setRootHint(false)}
      onDrop={(e) => {
        setRootHint(false);
        const fromKey = e.dataTransfer.getData(DND_SESSION);
        if (!fromKey) return;
        if ((e.target as HTMLElement).closest(".tree-row")) return;
        e.preventDefault();
        cb.onMoveSession(
          fromKey.split(".").map((n) => Number.parseInt(n, 10)),
          [],
          false,
        );
      }}
    >
      {tree.map((n, i) => (
        <Row key={i} node={n} path={[i]} depth={0} selectedKey={selectedKey} cb={cb} />
      ))}
      {tree.length === 0 && <div className="prop-empty">No sessions. Use File → Import connections…</div>}
    </div>
  );
}
