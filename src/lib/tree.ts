// Pure, immutable helpers for the session tree. No React state here — these are
// shared by the `useSessionTree` hook and any future consumers (search, import preview).

import type { SessionNode } from "../types";

/** Return the node at `path` (array of child indices), or null. */
export function getAt(tree: SessionNode[], path: number[]): SessionNode | null {
  let nodes = tree;
  let node: SessionNode | null = null;
  for (const i of path) {
    node = nodes[i] ?? null;
    if (!node) return null;
    nodes = node.children;
  }
  return node;
}

/** Return a new tree with `patch` merged into the node at `path`. */
export function updateAt(
  tree: SessionNode[],
  path: number[],
  patch: Partial<SessionNode>,
): SessionNode[] {
  if (path.length === 0) return tree;
  const [i, ...rest] = path;
  return tree.map((n, idx) => {
    if (idx !== i) return n;
    return rest.length === 0 ? { ...n, ...patch } : { ...n, children: updateAt(n.children, rest, patch) };
  });
}

/** Return a new tree with `node` inserted under `parentPath` (root when empty). */
export function insertAt(
  tree: SessionNode[],
  parentPath: number[],
  node: SessionNode,
): SessionNode[] {
  if (parentPath.length === 0) return [...tree, node];
  const [i, ...rest] = parentPath;
  return tree.map((n, idx) =>
    idx !== i ? n : { ...n, expanded: true, children: insertAt(n.children, rest, node) },
  );
}

/** Insert `node` at the exact child position described by `path`. */
function insertAtIndex(
  tree: SessionNode[],
  path: number[],
  node: SessionNode,
): SessionNode[] {
  if (path.length === 0) return [...tree, node];
  const [i, ...rest] = path;
  if (rest.length === 0) {
    const children = [...tree];
    children.splice(Math.max(0, Math.min(i, children.length)), 0, node);
    return children;
  }
  return tree.map((n, idx) =>
    idx !== i ? n : { ...n, expanded: true, children: insertAtIndex(n.children, rest, node) },
  );
}

/** Return a new tree with the node at `path` removed. */
export function removeAt(tree: SessionNode[], path: number[]): SessionNode[] {
  if (path.length === 0) return tree;
  const [i, ...rest] = path;
  if (rest.length === 0) return tree.filter((_, idx) => idx !== i);
  return tree.map((n, idx) => (idx !== i ? n : { ...n, children: removeAt(n.children, rest) }));
}

/** True if `path` is `ancestor` itself or lies underneath it. */
export function pathIsWithin(path: number[], ancestor: number[]): boolean {
  if (ancestor.length > path.length) return false;
  return ancestor.every((v, i) => path[i] === v);
}

/**
 * Adjust a path that was computed against the pre-removal tree so it stays
 * valid after `removeAt(tree, from)`: removing `from` shifts only the
 * siblings of `from` — i.e. indices at level `from.length - 1` under the
 * same parent prefix — so the destination only moves if it descends through
 * that parent and sits after `from` there.
 */
function shiftPathAfterRemoval(from: number[], to: number[]): number[] {
  const out = [...to];
  const k = from.length - 1;
  for (let i = 0; i < k; i++) {
    if (from[i] !== out[i]) return out;
  }
  if (out[k] > from[k]) out[k] -= 1;
  return out;
}

/**
 * Move the node at `from` into the folder at `toParent` (appended last).
 * The moved subtree keeps its object references, so vault keys tracked by
 * reference (see `connectionRefKeys`) survive the move. The caller must
 * ensure `toParent` is not inside `from`.
 */
export function moveAt(tree: SessionNode[], from: number[], toParent: number[]): SessionNode[] {
  const node = getAt(tree, from);
  if (!node) return tree;
  const target = shiftPathAfterRemoval(from, toParent);
  return insertAt(removeAt(tree, from), target, node);
}

/**
 * Move the node at `from` so it sits directly after the node at `targetPath`
 * (same parent, next sibling position) — the natural result of dropping a
 * session onto another session. Position math runs after the removal, so
 * `shiftPathAfterRemoval` keeps the destination stable.
 */
export function moveBeside(
  tree: SessionNode[],
  from: number[],
  targetPath: number[],
): SessionNode[] {
  const node = getAt(tree, from);
  if (!node) return tree;
  const dest = shiftPathAfterRemoval(from, targetPath);
  // "After" the target: one position past its (post-removal) index. An empty
  // destination path means the tree root — just append at the end.
  if (dest.length > 0) dest[dest.length - 1] += 1;
  return insertAtIndex(removeAt(tree, from), dest, node);
}

/** Find the numeric path of an exact node object reference (identity walk). */
export function findPathByRef(tree: SessionNode[], ref: SessionNode): number[] | null {
  const walk = (nodes: SessionNode[], prefix: number[]): number[] | null => {
    for (let i = 0; i < nodes.length; i++) {
      const path = [...prefix, i];
      if (nodes[i] === ref) return path;
      const hit = walk(nodes[i].children, path);
      if (hit) return hit;
    }
    return null;
  };
  return walk(tree, []);
}

/**
 * Vault path key for every connection, tracked by node object reference.
 * Structure-only edits (moving a session between folders) keep references,
 * so comparing before/after maps yields exactly the connections whose name
 * path — and therefore vault key — changed.
 */
export function connectionRefKeys(tree: SessionNode[]): Map<SessionNode, string> {
  const out = new Map<SessionNode, string>();
  const walk = (nodes: SessionNode[], prefix: string[]) => {
    for (const n of nodes) {
      const p = [...prefix, n.name];
      if (n.type === "Connection") out.set(n, p.join("/"));
      walk(n.children, p);
    }
  };
  walk(tree, []);
  return out;
}

/** Count connection (host) nodes in the tree. */
export function countConnections(tree: SessionNode[]): number {
  let n = 0;
  const walk = (nodes: SessionNode[]) => {
    for (const x of nodes) {
      if (x.type === "Connection") n += 1;
      if (x.children.length) walk(x.children);
    }
  };
  walk(tree);
  return n;
}

/** Map `fn` over every node, preserving structure. */
export function mapAll(
  tree: SessionNode[],
  fn: (n: SessionNode) => SessionNode,
): SessionNode[] {
  return tree.map((n) => fn({ ...n, children: n.children.length ? mapAll(n.children, fn) : [] }));
}

/**
 * Stable vault key for the node at `path`: the ancestor names joined by "/".
 * Used to associate a session's password with its vault entry.
 */
export function pathKey(tree: SessionNode[], path: number[]): string {
  const names: string[] = [];
  let nodes = tree;
  for (const i of path) {
    const n = nodes[i];
    if (!n) return "";
    names.push(n.name);
    nodes = n.children;
  }
  return names.join("/");
}

/** Find the numeric path of the connection whose stable name path is `key`. */
export function findPathByKey(tree: SessionNode[], key: string): number[] | null {
  let found: number[] | null = null;
  const walk = (nodes: SessionNode[], prefix: number[]) => {
    if (found) return;
    for (let i = 0; i < nodes.length; i++) {
      const n = nodes[i];
      const path = [...prefix, i];
      if (pathKey(tree, path) === key && n.type === "Connection") {
        found = path;
        return;
      }
      walk(n.children, path);
      if (found) return;
    }
  };
  walk(tree, []);
  return found;
}

/**
 * All current vault path keys (one per connection) in the tree. Used to avoid
 * deleting a still-live entry when migrating keys after a rename (issue #32).
 */
export function vaultKeys(tree: SessionNode[]): Set<string> {
  const keys = new Set<string>();
  const walk = (nodes: SessionNode[], prefix: string[]) => {
    for (const n of nodes) {
      const p = [...prefix, n.name];
      if (n.type === "Connection") keys.add(p.join("/"));
      walk(n.children, p);
    }
  };
  walk(tree, []);
  return keys;
}

/**
 * Vault-key migration pairs after a rename (issue #32): walks the pre- and
 * post-update trees in lockstep (an update only patches fields, never
 * structure) and returns (oldKey, newKey) for every connection whose name path
 * changed, so its vault password entry can be moved to the post-rename key.
 * A folder rename yields one pair per descendant connection.
 */
export function passwordKeyMigrations(
  oldTree: SessionNode[],
  newTree: SessionNode[],
): Array<[string, string]> {
  const pairs: Array<[string, string]> = [];
  const walk = (
    a: SessionNode | undefined,
    b: SessionNode,
    oldPrefix: string[],
    newPrefix: string[],
  ) => {
    const oldPath = [...oldPrefix, a?.name ?? b.name];
    const newPath = [...newPrefix, b.name];
    if (b.type === "Connection") {
      const oldKey = oldPath.join("/");
      const newKey = newPath.join("/");
      if (oldKey !== newKey) pairs.push([oldKey, newKey]);
    }
    for (let i = 0; i < b.children.length; i++) {
      walk(a?.children[i], b.children[i], oldPath, newPath);
    }
  };
  for (let i = 0; i < newTree.length; i++) {
    walk(oldTree[i], newTree[i], [], []);
  }
  return pairs;
}

/** Return a new tree with connection passwords filled from a vault map (path key -> password). */
export function applyPasswords(
  tree: SessionNode[],
  map: Record<string, string>,
): SessionNode[] {
  const walk = (nodes: SessionNode[], prefix: string[]): SessionNode[] =>
    nodes.map((n) => {
      const path = [...prefix, n.name];
      const key = path.join("/");
      const next =
        n.type === "Connection" && map[key] ? { ...n, password: map[key] } : n;
      return { ...next, children: n.children.length ? walk(n.children, path) : [] };
    });
  return walk(tree, []);
}

/** Return a new tree with every connection password cleared (used on lock). */
export function clearPasswords(tree: SessionNode[]): SessionNode[] {
  return mapAll(tree, (n) => (n.type === "Connection" ? { ...n, password: "" } : n));
}

/** Generate a unique id (crypto.randomUUID when available). */
export function uid(): string {
  const c = globalThis.crypto as Crypto | undefined;
  if (c && typeof c.randomUUID === "function") return c.randomUUID();
  return `t${Date.now().toString(36)}${Math.random().toString(36).slice(2, 8)}`;
}