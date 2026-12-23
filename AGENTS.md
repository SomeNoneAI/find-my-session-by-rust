# AGENTS.md — find-my-session-by-rust

`find-my-session-by-rust` is the pure-Rust port of the non-UI core of `../find-my-session` (CLI, MCP stdio server, 23 coding-agent harness adapters, live status API, and Agent Skill support). Web UI (`fms_ui`) is explicitly excluded.

## Reference Repository (Read-Only)

- Sibling Python reference implementation: `../find-my-session`
  - Core engine: `../find-my-session/core/fms_lib/`
  - Harness adapters: `../find-my-session/core/fms_lib/harnesses/*.py`
  - Synthetic fixtures & tests: `../find-my-session/tests/`
- **Never modify anything inside `../find-my-session`.** Treat it strictly as a read-only oracle.

## Confirmed Architecture Decisions

1. **Pure-Rust Zstd**: Use `ruzstd` via `fms_core::zstd_io` (no external `zstd` CLI or C `libzstd` dependency).
2. **Rust-Native `doctor`**: `fms doctor --json` emits `runtime`, `platform`, and `zstd: { available: true, native: true, backend: "ruzstd", hint: "" }`.
3. **Intentional Edge-Case Fixes**:
   - `fms resume` rejects `--json` combined with `--exec` (exit code 2).
   - `fms latest <query>` ranks all matching sessions by `updated` descending before applying `--limit`.
4. **Read-Only & Offline**:
   - Never write to, lock, or create sidecar files (`-wal`, `-shm`, `-journal`, caches) inside any user session store.
   - Open all SQLite stores via `fms_core::sqlite_ro::open_readonly` (`?mode=ro`, falling back to `?mode=ro&immutable=1`).
   - Never add HTTP or network dependencies to `Cargo.toml`.

## Adding / Porting a Harness Adapter

1. Read the reference spec in `docs/references/<harness>.md` and the Python oracle in `../find-my-session/core/fms_lib/harnesses/<harness>.py`.
2. **One directory per harness** under `crates/fms-core/src/harnesses/<harness>/` with clear internal responsibility split:
   - `mod.rs` — adapter struct, metadata constants (`name`, `aliases`, `variants`, `store_hint`), and `HarnessAdapter` trait wiring (`resume_argv`, `find`, `owns`, `contains`, etc.).
   - `store.rs` — env overrides (`FMS_*_HOME` / `FMS_*_APP_DB`), default home resolution, candidate path discovery, subagent/placeholder filtering, and external index/archive/todo file discovery.
   - `parser.rs` — record parsing, prompt wrapper stripping & human-prompt detection, assistant/tool/edited-file/compaction/todo extraction helpers.
   - `loader.rs` — `summarize` (bounded head/tail or index scan), `load` (single-pass streaming `SessionDetail`), `iter_prompts`, and `usage_summary`.
   - `tests.rs` — synthetic unit tests (`#[cfg(test)] mod tests;` wired from `mod.rs`).
   - Add focused extra files (e.g. `db.rs` for SQLite metadata/queries, `stitch.rs` for Codex rollout stitching) whenever a harness has a distinct subsystem; for shared twin-edition families (`qoder_family/`, `workbuddy_family/`, `antigravity_family/`), split the shared internals the same way inside the family directory and keep each edition's directory (`qoder/`, `qoder_cn/`, etc.) as a thin configuration entrypoint.
3. Export the module in `crates/fms-core/src/harnesses/mod.rs` and move the harness from `PLANNED` to `ready_adapters()` in `crates/fms-core/src/registry.rs`, keeping exact canonical `name`, `aliases`, `variants`, and `store_hint`.
4. Follow Rust safety & parity rules in `docs/implementation-guide.md` (Section 9):
   - Always truncate strings by Unicode chars (`util::one_line` / `util::block_text`), never UTF-8 byte offsets.
   - Always tolerate invalid UTF-8 (`from_utf8_lossy`) and corrupt/partial JSON lines.
   - Keep `summarize()` bounded to head/tail slices or index metadata; keep `load()` and `iter_prompts()` streaming with bounded memory.
5. Verify against the automatic Python-vs-Rust differential test suite (it picks up every `READY` adapter automatically!):

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## Repo Hygiene

- Fixtures committed to this repo must be 100% synthetic (never real transcripts, emails, tokens, or personal paths).
- Do not commit or push unless explicitly requested by the user.
