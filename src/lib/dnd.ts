// Shared HTML5 drag-and-drop payload types.
//
//   DND_TAB     — an open tab id, dragged between panes (WorkArea) or the tab
//                 strip (TabStrip).
//   DND_SESSION — a session tree path ("0.2.1") dragged from the Connections
//                 sidebar: onto a pane to open the session there, or onto
//                 another tree row/folder to re-file it (issue #79).

export const DND_TAB = "text/nux-tab";
export const DND_SESSION = "text/nux-session";
