# Changelog

## 0.2.1 — 2026-12-11

- Exclude generated Tauri permission metadata from source packages so Windows
  builds can package both crates after testing the optional adapters.

## 0.2.0 — 2026-12-11

- Add opt-in Tauri adapters for the terminal and agent engines.
- Add Node.js and .NET agent hosts alongside the Rust runtime.
- Expose provider model, effort, speed, and permission choices to host applications.
- Add workspace-scoped model discovery and native ephemeral sessions and forks
  for supported providers.

## 0.1.1 — 2026-10-27

- Refresh the project and crate READMEs with Frame branding, package badges,
  quick starts, and crates.io and GitHub Release installation instructions.
- Publish verified development builds from main and stable versions from tags
  through crates.io trusted publishing, without a stored publishing token.
- Keep GitHub Releases as an alternative source for downloadable crate archives.

## 0.1.0

- Establish Frame Server as a separate Cargo workspace.
- Preserve the Frame agent connector library and optional JSONL executable.
- Extract a framework-independent terminal engine with owner-scoped sessions.
- Add package documentation, embedded examples, tests, and release packaging.
