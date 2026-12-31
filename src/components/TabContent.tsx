// Renders one tab's live view (xterm terminal or SFTP commander) into a
// stable, per-tab DOM container.
//
// Mount model (v0.5.1 session-stability fix): the App keeps exactly ONE
// mounted TabContent per open tab, and each instance owns a persistent
// container div created once on mount. That container is imperatively
// re-parented (appendChild) between the hidden `.content-stage` (parked)
// and the leaf pane slot currently showing the tab. The createPortal
// target is therefore a constant for the lifetime of the tab, so React
// never unmounts the subtree — the underlying PTY/SFTP session is created
// once and survives opening new tabs, splits, drags, zoom and page
// switches. Previously the portal target was the per-leaf `.pane-slot`,
// which layout operations (ensureLayout/splitLeaf/normalize) recreate with
// fresh leaf ids; that remount ran TerminalView's cleanup and called
// ptyClose, killing the session's ssh process and any long-running job.

import { useEffect, useRef } from "react";
import { createPortal } from "react-dom";
import type { Tab, TerminalSettings, TransferSettings } from "../types";
import { TerminalView } from "./TerminalView";
import { CommanderView } from "./CommanderView";

interface Props {
  tab: Tab;
  /** The leaf slot div currently showing this tab (null = parked in the stage). */
  slot: HTMLElement | null;
  /** True when this tab's leaf is the active one (drives focus + refit). */
  active: boolean;
  term: TerminalSettings;
  transfer: TransferSettings;
  onToast: (msg: string, kind?: "info" | "success" | "error") => void;
  /** Ctrl+T in the commander opens a terminal tab for the same host. */
  onOpenTerminal: (tab: Tab) => void;
  /** PTY exit for a terminal tab: mark it in the tabs store (issue #132). */
  onExit: (tabId: string) => void;
}

export function TabContent({ tab, slot, active, term, transfer, onToast, onOpenTerminal, onExit }: Props) {
  // Hidden parking spot inside `.content-stage`: the container lives here
  // whenever no pane is showing this tab.
  const parkRef = useRef<HTMLDivElement>(null);

  // The stable container: created exactly once per mounted tab and never
  // replaced. Its constant identity is what keeps the React portal subtree
  // (and therefore the PTY/SFTP session) mounted across every layout change.
  const containerRef = useRef<HTMLDivElement | null>(null);
  if (!containerRef.current) {
    const el = document.createElement("div");
    el.className = "tab-host";
    containerRef.current = el;
  }
  const container = containerRef.current;

  // Move the stable container between the parking spot and the leaf slot.
  // appendChild is idempotent and MOVES the node without destroying it, so
  // no React reconciliation happens — the live session is untouched. When
  // `slot` becomes null (tab parked, page switch, pane closed) the
  // container is simply parked in the hidden stage.
  useEffect(() => {
    (slot ?? parkRef.current)?.appendChild(container);
  }, [slot, container]);

  const view =
    tab.kind === "commander" ? (
      <CommanderView tab={tab} active={active} transfer={transfer} onToast={onToast} onOpenTerminal={onOpenTerminal} />
    ) : (
      <TerminalView tab={tab} active={active} term={term} onExit={onExit} />
    );

  return (
    <>
      <div className="tab-stage-slot" ref={parkRef} />
      {createPortal(view, container)}
    </>
  );
}
