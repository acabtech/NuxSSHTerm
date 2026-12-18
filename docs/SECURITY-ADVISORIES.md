# Dependabot alert assessments

Running log of dependency-security triage for this repository: what each
alert means for NuxSSHTerm specifically, what was done, and what remains.

## 2026-12-17 — GHSA-wrw7-89jp-8q8g (`glib` < 0.20) — dismissed as tolerable risk

**Alert:** Dependabot #1. Unsound `Iterator`/`DoubleEndedIterator` impls for
`glib::VariantStrIter` (memory-safety unsoundness in the gtk-rs `glib` crate).
Severity: medium, ecosystem: cargo, scope: runtime, path: `src-tauri/Cargo.lock`.

**Version state:** `glib 0.18.5` in our lock; fixed version per the advisory is
**0.20.0** (vulnerable range ≥ 0.15.0, < 0.20.0).

**Blast radius assessment:**

- **Entry path.** `glib` is not a direct dependency. It reaches our tree only
  through Tauri's Linux windowing stack: `tauri 2.12.1` → `gtk 0.18` / `tao` /
  `muda` / `atk` → `glib 0.18`. No other platform pulls it.
- **Reachability from app code.** The unsoundness lives in
  `glib::VariantStrIter`, a variant-iteration helper. A repo-wide grep shows
  NuxSSHTerm calls no `glib` API directly; iteration of that type can only
  occur inside Tauri/tao/gtk internals, and none of their code paths that we
  exercise iterate string-array GVariants in a way that hits the unsound
  impl. Practical exploitability from session data: not demonstrated and not
  expected — no untrusted input is routed into glib variant iteration.
- **Fix availability in-graph.** The gtk-rs crates move as a versioned stack:
  `gtk 0.18` pins `glib ^0.18`, so `cargo update -p glib` cannot reach 0.20
  without `cargo update` refusing the semver requirement. Moving to `glib
  ≥ 0.20` requires a Tauri release built on `gtk 0.19+`/`glib 0.20+` (Tauri's
  latest stable, 2.12.1, still pins `gtk ^0.18`; only 3.0.0-alpha has moved
  stacks). A Tauri 3.0-alpha migration — breaking API, plugins, and release
  workflow — is a far larger blast radius than an unreachable medium
  unsoundness.

**Decision:** dismissed as `tolerable_risk` with the assessment summarized in
the alert comment. No code or lockfile change was possible or warranted this
round; `Cargo.lock` was verified to already be at the newest semver-compatible
versions (`cargo update --dry-run` reports zero updates).

**Re-check trigger:** every Tauri minor bump (`cargo update -p tauri`) —
verify `cargo tree -i glib` for a ≥ 0.20 version, then re-test and re-pin.
Once Tauri's stable line ships on the gtk-rs 0.19+/glib 0.20 stack, this
resolves naturally with a routine update.

## 2026-12-17 — alerts #2–#8 (`vite`, `launch-editor`, `cookie`) — already fixed

All seven remaining alerts were in state `fixed` at triage time (the lockfiles
already contain patched versions: `vite` and `launch-editor` advisories are
development-scope npm packages, `cookie` was previously updated in the Rust
tree). No action needed; they are listed here for the audit trail:

- #4/#6/#7 (high/medium): `launch-editor` via `vite` — dev-server-only,
  Windows-relevant editor-command issues; patched in our lock.
- #2/#3/#5 (low/medium): `vite` dev-server path/origin issues —
  development scope only, not shipped in the AppImage/deb; patched.
- #8 (medium): `cookie` nonce reuse after fork — patched in `Cargo.lock`.
