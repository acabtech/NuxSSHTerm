// Tileable work area (v0.5.0): renders the layout tree as panes with a
// "slot" div per leaf. TabContent portals the live terminal/commander DOM
// into whichever slot its tab currently occupies — see TabContent.tsx.
//
// Drag and drop:
//   * a tab dragged onto a pane   → move that tab into the pane (swap)
//   * a session dragged from the Connections sidebar onto a pane → open it there
//   * a tab dragged onto a gutter → split the neighbor pane, drop tab inside
//   * gutters are mouse-draggable to resize the split they sit in.
//
// Maximize (issue #18 / #79): the maximized pane takes the work area minus a
// configurable minimum share that the other panes keep, so they remain
// visible as narrow strips. Clicking one of those strips moves the maximize
// to the clicked pane instead of hiding it.

import { useCallback, useRef, useState } from "react";
import type { LayoutNode } from "../types";
import type { Tab } from "../types";
import { applyZoomSizes, collectLeaves } from "../hooks/useLayout";
import { DND_SESSION, DND_TAB } from "../lib/dnd";
import { Icon } from "./Icon";

export { DND_TAB };

interface WorkAreaProps {
  node: LayoutNode;
  tabs: Tab[];
  activeLeafId: string | null;
  /** Leaf currently maximized (issue #18); siblings stay visible at a minimum share (issue #79). */
  zoomedLeafId: string | null;
  /** Minimum share (%) a split sibling keeps during gutter drags (issue #18). */
  minPaneSize: number;
  /** Share (%) non-maximized panes keep while one pane is maximized (issue #79). */
  minimizedPaneSize: number;
  onSplit: (leafId: string, dir: "row" | "col") => void;
  onClosePane: (leafId: string) => void;
  onMoveTab: (leafId: string, tabId: string) => void;
  /** Drop a tab onto a gutter: split the leaf on the given side. */
  onSplitForTab: (leafId: string, tabId: string, dir: "row" | "col") => void;
  onResize: (splitId: string, sizes: number[]) => void;
  onSlot: (leafId: string, el: HTMLElement | null) => void;
  onNewShell: () => void;
  /** Toggle maximize/zoom for a leaf (issue #18). */
  onToggleZoom: (leafId: string) => void;
  /**
   * A pane was clicked: focus it (and make its tab current); while another
   * pane is maximized, move the maximize here (issue #79).
   */
  onActivateLeaf: (leafId: string, tabId: string | null) => void;
  /** A session from the Connections sidebar was dropped onto a pane. */
  onDropSession: (leafId: string, sessionPath: number[]) => void;
}

function leafTab(tabs: Tab[], node: Extract<LayoutNode, { kind: "leaf" }>): Tab | undefined {
  return node.tabId ? tabs.find((t) => t.id === node.tabId) : undefined;
}

export function WorkArea(props: WorkAreaProps) {
  const leafCount = collectLeaves(props.node).length;

  const render = (node: LayoutNode): React.ReactNode => {
    if (node.kind === "leaf") {
      return <LeafPane {...props} node={node} canClose={leafCount > 1 || node.tabId !== null} />;
    }
    return <SplitPane {...props} node={node} render={render} />;
  };

  // Maximized pane (issue #18/#79): keep rendering the whole tree, but clamp
  // the siblings along the path to the zoomed leaf to `minimizedPaneSize`%
  // so they stay visible as narrow strips. The stored layout is unchanged —
  // this is a render-time adjustment (applyZoomSizes).
  const zoomed = props.zoomedLeafId ?? null;
  const shown = zoomed ? applyZoomSizes(props.node, zoomed, props.minimizedPaneSize) : props.node;
  return <div className={`tile-area${zoomed ? " zoomed" : ""}`}>{render(shown)}</div>;
}

/* ------------------------------- leaf pane ------------------------------- */

function LeafPane({
  node,
  tabs,
  activeLeafId,
  canClose,
  zoomedLeafId,
  onSplit,
  onClosePane,
  onMoveTab,
  onSlot,
  onNewShell,
  onToggleZoom,
  onActivateLeaf,
  onDropSession,
}: WorkAreaProps & { node: Extract<LayoutNode, { kind: "leaf" }>; canClose: boolean }) {
  const [over, setOver] = useState<"none" | "tab" | "session">("none");
  const tab = leafTab(tabs, node);
  const active = activeLeafId === node.id;
  const zoomed = zoomedLeafId === node.id;
  const minimized = zoomedLeafId !== null && !zoomed;

  const slotCb = useCallback(
    (el: HTMLElement | null) => {
      onSlot(node.id, el);
    },
    [node.id, onSlot],
  );

  const dropPath = (key: string): number[] | null => {
    const parts = key.split(".").map((n) => Number.parseInt(n, 10));
    return parts.length > 0 && parts.every((n) => Number.isInteger(n) && n >= 0) ? parts : null;
  };

  return (
    <div
      className={`pane${active ? " active" : ""}${over !== "none" ? " drag-over" : ""}${zoomed ? " zoomed" : ""}${minimized ? " minimized" : ""}`}
      // Click anywhere in a pane to focus it; while a pane is maximized this
      // also moves the maximize to the clicked pane (issue #79). Capture
      // phase so xterm's application-mouse-mode handler (which stops
      // propagation) can't swallow the click. Skip clicks that land on the
      // pane-head tools so their buttons keep their own single-click
      // semantics.
      onMouseDownCapture={(e) => {
        if ((e.target as HTMLElement).closest(".pane-tools")) return;
        onActivateLeaf(node.id, tab?.id ?? null);
      }}
      onDragOver={(e) => {
        if (e.dataTransfer.types.includes(DND_TAB)) {
          e.preventDefault();
          setOver("tab");
        } else if (e.dataTransfer.types.includes(DND_SESSION)) {
          e.preventDefault();
          setOver("session");
        }
      }}
      onDragLeave={() => setOver("none")}
      onDrop={(e) => {
        setOver("none");
        const dragged = e.dataTransfer.getData(DND_TAB);
        if (dragged) {
          e.preventDefault();
          onMoveTab(node.id, dragged);
          return;
        }
        const sessionKey = e.dataTransfer.getData(DND_SESSION);
        if (sessionKey) {
          e.preventDefault();
          const path = dropPath(sessionKey);
          if (path) onDropSession(node.id, path);
        }
      }}
    >
      <div className="pane-head">
        <span className="pane-title">
          {tab ? (
            <>
              <Icon name={tab.kind === "commander" ? "transfer" : "terminal"} size={13} /> {tab.title}
            </>
          ) : (
            "Empty pane"
          )}
        </span>
        <div className="pane-tools">
          <button
            className="icon-btn"
            title={zoomed ? "Restore pane (un-maximize)" : "Maximize pane"}
            aria-label={zoomed ? "Restore pane" : "Maximize pane"}
            onClick={() => onToggleZoom(node.id)}
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden>
              {zoomed ? (
                <>
                  <path d="M9 3H3v6M15 21h6v-6" />
                  <path d="M3 3l7 7M21 21l-7-7" />
                </>
              ) : (
                <>
                  <path d="M3 9V3h6M21 15v6h-6" />
                  <path d="M21 3l-7 7M3 21l7-7" />
                </>
              )}
            </svg>
          </button>
          <button className="icon-btn" title="Split right" aria-label="Split right" onClick={() => onSplit(node.id, "row")}>
            <Icon name="splitH" size={13} />
          </button>
          <button className="icon-btn" title="Split down" aria-label="Split down" onClick={() => onSplit(node.id, "col")}>
            <Icon name="splitV" size={13} />
          </button>
          {canClose && (
            <button className="icon-btn" title="Close pane" aria-label="Close pane" onClick={() => onClosePane(node.id)}>
              <Icon name="close" size={13} />
            </button>
          )}
        </div>
      </div>
      <div className="pane-body">
        <div className="pane-slot" ref={slotCb} />
        {!tab && (
          <div className="pane-empty">
            No session in this pane. Drag a tab here,{" "}
            <button className="linklike" onClick={onNewShell}>
              open a local shell
            </button>{" "}
            or double-click a connection.
          </div>
        )}
      </div>
    </div>
  );
}

/* ------------------------------- split node ------------------------------ */

function SplitPane({
  node,
  onResize,
  onSplitForTab,
  minPaneSize,
  render,
}: WorkAreaProps & { node: Extract<LayoutNode, { kind: "split" }>; render: (n: LayoutNode) => React.ReactNode }) {
  const isRow = node.dir === "row";
  const dragRef = useRef<{ gutter: number; rect: DOMRect; sizes: number[]; startX: number; startY: number } | null>(null);

  const startResize = (e: React.MouseEvent, gutter: number, splitEl: HTMLElement) => {
    e.preventDefault();
    splitEl.dataset.resizing = "1";
    dragRef.current = {
      gutter,
      rect: splitEl.getBoundingClientRect(),
      sizes: [...node.sizes],
      startX: e.clientX,
      startY: e.clientY,
    };
    const move = (ev: MouseEvent) => {
      const d = dragRef.current;
      if (!d) return;
      const total = isRow ? d.rect.width : d.rect.height;
      const deltaPx = isRow ? ev.clientX - d.startX : ev.clientY - d.startY;
      const sum = d.sizes[d.gutter] + d.sizes[d.gutter + 1];
      const moved = d.sizes[d.gutter] + (deltaPx / total) * 100;
      const floor = Math.min(Math.max(minPaneSize, 5), Math.max(5, sum - minPaneSize));
      const a = Math.min(Math.max(moved, floor), sum - floor);
      const next = [...d.sizes];
      next[d.gutter] = a;
      next[d.gutter + 1] = sum - a;
      onResize(node.id, next);
    };
    const up = () => {
      dragRef.current = null;
      splitEl.dataset.resizing = "";
      delete splitEl.dataset.resizing;
      window.removeEventListener("mousemove", move);
      window.removeEventListener("mouseup", up);
    };
    window.addEventListener("mousemove", move);
    window.addEventListener("mouseup", up);
  };

  return (
    <div className={`split ${isRow ? "row" : "col"}`} data-split={node.id}>
      {node.children.map((child, idx) => {
        const prev = idx > 0 ? node.children[idx - 1] : null;
        return (
          <div key={child.id} className="split-child" style={{ flexGrow: node.sizes[idx] ?? 1, flexBasis: 0 }}>
            {prev && (
              <div
                className={`gutter ${isRow ? "v" : "h"}`}
                title="Drag to resize · drop a tab here to split"
                onMouseDown={(e) => {
                  const el =
                    (e.currentTarget.closest(".split") as HTMLElement) ?? e.currentTarget.parentElement!;
                  startResize(e, idx - 1, el);
                }}
                onDragOver={(e) => {
                  if (e.dataTransfer.types.includes(DND_TAB)) e.preventDefault();
                }}
                onDrop={(e) => {
                  const dragged = e.dataTransfer.getData(DND_TAB);
                  if (!dragged) return;
                  e.preventDefault();
                  e.stopPropagation();
                  // Split the leaf on the left/upper side of this gutter.
                  const targetLeaf = prev.kind === "leaf" ? prev : collectLeaves(prev).slice(-1)[0];
                  if (targetLeaf) onSplitForTab(targetLeaf.id, dragged, isRow ? "row" : "col");
                }}
              />
            )}
            {render(child)}
          </div>
        );
      })}
    </div>
  );
}
