import { useCallback, useEffect, useRef, useState } from "react";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import { base64ToBytes, onPtyData, onPtyExit, ptyClose, ptyOpen, ptyResize, ptyWrite } from "../api";
import type { Tab, TerminalSettings } from "../types";

/**
 * One xterm.js terminal bound to one PTY session.
 *
 * v0.5.0 mount model: App keeps exactly one TerminalView mounted per tab and
 * relocates its DOM into a pane slot via `createPortal` (see TabContent.tsx),
 * so the terminal survives tiling, tab drags and page switches. The root is a
 * plain `.term-pane` filling its slot; no `hidden` classes anymore.
 */

/** tab.id -> live Terminal, so menu actions can reach the right instance. */
const terms = new Map<string, Terminal>();

/**
 * Below these host sizes the terminal keeps its current geometry instead of
 * re-fitting: panes minimized by a maximized sibling (issue #79) — or squeezed
 * by a gutter drag — must not change the running program's columns, or its
 * word-wrap would rearrange everything. Content is simply clipped/scrolls and
 * grows back to its real size when the pane is restored.
 */
const MIN_FIT_WIDTH = 200;
const MIN_FIT_HEIGHT = 100;

/**
 * Copy the current xterm selection for `tabId` into the clipboard.
 * Returns false when there is no such terminal or no selection active
 * (the caller then falls back to the system-clipboard copy path).
 */
export function termCopySelection(tabId: string): boolean {
  const term = terms.get(tabId);
  if (!term || !term.hasSelection()) return false;
  const sel = term.getSelection();
  if (!sel) return false;
  void navigator.clipboard.writeText(sel).catch(() => {});
  return true;
}

export function TerminalView({
  tab,
  active,
  term: termSettings,
  onExit,
}: {
  tab: Tab;
  active: boolean;
  term: TerminalSettings;
  /** PTY exit: also marks the tab in the shared tabs store (issue #132). */
  onExit: (tabId: string) => void;
}) {
  const hostRef = useRef<HTMLDivElement>(null);
  const termRef = useRef<Terminal | null>(null);
  const fitRef = useRef<FitAddon | null>(null);
  const [exited, setExited] = useState(false);

  /** Fit unless the host is too small to matter — see MIN_FIT_WIDTH/HEIGHT. */
  const fitGuarded = useCallback(
    (force = false) => {
      const host = hostRef.current;
      const fit = fitRef.current;
      const term = termRef.current;
      if (!host || !fit || !term) return;
      const tiny = host.clientWidth < MIN_FIT_WIDTH || host.clientHeight < MIN_FIT_HEIGHT;
      if (tiny && !force && term.cols > 2 && term.rows > 2) return; // keep geometry, no re-wrap
      try {
        fit.fit();
        void ptyResize(tab.id, term.cols, term.rows).catch(() => {});
      } catch {
        /* ignore */
      }
    },
    [tab.id],
  );

  // create terminal + pty (once)
  useEffect(() => {
    const host = hostRef.current;
    if (!host || termRef.current) return;

    const term = new Terminal({
      fontFamily: termSettings.fontFamily || '"JetBrains Mono", ui-monospace, "DejaVu Sans Mono", Consolas, monospace',
      fontSize: termSettings.fontSize,
      cursorBlink: termSettings.cursorBlink,
      cursorStyle: termSettings.cursorStyle,
      scrollback: termSettings.scrollback,
      allowProposedApi: true,
      theme: {
        background: "#0b1017",
        foreground: "#d4d4d4",
        cursor: "#d4d4d4",
        selectionBackground: "#2b4a68",
        black: "#000000",
        red: "#cd3131",
        green: "#0dbc79",
        yellow: "#e5e510",
        blue: "#2472c8",
        magenta: "#bc3fbc",
        cyan: "#11a8cd",
        white: "#e5e5e5",
        brightBlack: "#666666",
        brightRed: "#f14c4c",
        brightGreen: "#23d18b",
        brightYellow: "#f5f543",
        brightBlue: "#3b8eea",
        brightMagenta: "#d670d6",
        brightCyan: "#29b8db",
        brightWhite: "#ffffff",
      },
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(host);
    terms.set(tab.id, term);
    termRef.current = term;
    fitRef.current = fit;
    fitGuarded();

    // wire events BEFORE spawning so no early output is lost
    let unData: (() => void) | undefined;
    let unExit: (() => void) | undefined;
    let disposed = false;
    const unlistenAll = () => {
      unData?.();
      unExit?.();
      unData = undefined;
      unExit = undefined;
    };

    (async () => {
      const stopData = await onPtyData((e) => {
        if (!disposed && e.id === tab.id) term.write(base64ToBytes(e.data));
      });
      // Cleanup may have run while the listen() promise was pending. Unlisten
      // immediately rather than leaving a subscription on a disposed term
      // (issue #30).
      if (disposed) {
        stopData();
        return;
      }
      unData = stopData;

      const stopExit = await onPtyExit((e) => {
        if (!disposed && e.id === tab.id) {
          setExited(true);
          onExit(tab.id);
          term.write("\r\n\x1b[33m[session closed]\x1b[0m\r\n");
        }
      });
      if (disposed) {
        stopExit();
        unlistenAll();
        return;
      }
      unExit = stopExit;

      try {
        // The awaits above gave cleanup a window to run: if the tab was
        // unmounted while listeners were being installed, do not open a
        // backend session that nothing would close (issue #62).
        if (disposed) return;
        await ptyOpen(tab.id, tab.spec, term.cols, term.rows, tab.password);
        // ptyOpen raced with cleanup after this check: close the session we
        // just opened so it cannot linger as an orphan (issue #62).
        if (disposed) {
          void ptyClose(tab.id).catch(() => {});
          return;
        }
      } catch (err) {
        if (!disposed) term.write(`\x1b[31mFailed to start session: ${String(err)}\x1b[0m\r\n`);
      }
    })();

    const onDataSub = term.onData((d) => {
      void ptyWrite(tab.id, d).catch(() => {});
    });

    const ro = new ResizeObserver(() => fitGuarded());
    ro.observe(host);

    return () => {
      disposed = true;
      ro.disconnect();
      onDataSub.dispose();
      unlistenAll();
      terms.delete(tab.id);
      void ptyClose(tab.id).catch(() => {});
      term.dispose();
      termRef.current = null;
      fitRef.current = null;
    };
    // tab.id is the session identity; spec/title/settings changes must not respawn the pty
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tab.id]);

  // live-apply terminal settings without respawning
  useEffect(() => {
    const t = termRef.current;
    if (!t) return;
    t.options.fontSize = termSettings.fontSize;
    t.options.fontFamily = termSettings.fontFamily;
    t.options.cursorBlink = termSettings.cursorBlink;
    t.options.cursorStyle = termSettings.cursorStyle;
    t.options.scrollback = termSettings.scrollback;
    try {
      fitGuarded();
    } catch {
      /* ignore */
    }
  }, [termSettings.fontSize, termSettings.fontFamily, termSettings.cursorBlink, termSettings.cursorStyle, termSettings.scrollback, tab.id, fitGuarded]);

  // terminal bell (visual + optional sound)
  useEffect(() => {
    const t = termRef.current;
    const host = hostRef.current;
    if (!t || !host) return;
    const bell = termSettings.bellStyle;
    if (bell === "none") return;

    const playBeep = () => {
      try {
        const Ctx = window.AudioContext || (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
        if (!Ctx) return;
        const ctx = new Ctx();
        const osc = ctx.createOscillator();
        const gain = ctx.createGain();
        osc.type = "sine";
        osc.frequency.value = 880;
        gain.gain.value = 0.08;
        osc.connect(gain);
        gain.connect(ctx.destination);
        osc.start();
        osc.stop(ctx.currentTime + 0.12);
        osc.onended = () => {
          void ctx.close().catch(() => {});
        };
      } catch {
        // ignore audio errors
      }
    };

    let flashTimer: number | null = null;
    const showVisual = () => {
      if (flashTimer !== null) window.clearTimeout(flashTimer);
      host.classList.remove("term-bell-flash");
      // force reflow to restart animation
      void host.offsetWidth;
      host.classList.add("term-bell-flash");
      flashTimer = window.setTimeout(() => {
        host.classList.remove("term-bell-flash");
        flashTimer = null;
      }, 220);
    };

    const sub = t.onBell(() => {
      if (bell === "visual" || bell === "both") showVisual();
      if (bell === "sound" || bell === "both") playBeep();
    });

    return () => {
      sub.dispose();
      if (flashTimer !== null) window.clearTimeout(flashTimer);
      host.classList.remove("term-bell-flash");
    };
  }, [termSettings.bellStyle, tab.id]);

  // refit + focus when this tab becomes visible
  useEffect(() => {
    if (!active || !termRef.current || !fitRef.current) return;
    const t = window.setTimeout(() => {
      try {
        fitGuarded();
        termRef.current?.focus();
      } catch {
        /* ignore */
      }
    }, 30);
    return () => window.clearTimeout(t);
  }, [active, tab.id, fitGuarded]);

  return (
    <div className="term-pane">
      <div className="term-host" ref={hostRef} />
      {exited && (
        <div className="term-missing">
          Session closed. Press the ✕ on the tab to close it, or reopen the connection.
        </div>
      )}
    </div>
  );
}