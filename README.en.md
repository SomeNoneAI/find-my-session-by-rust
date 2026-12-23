# find-my-session-by-rust

[中文说明](README.md)

Pure-Rust, strictly read-only, offline coding-agent session finder, MCP stdio server, and live session status library — porting the full non-UI surface of `find-my-session` (v0.2.3) across **23 ready harnesses** (plus `cline-vscode` as `planned`) and consolidating high-frequency read-only live status scanning (`fms_core::live`).

## Key Capabilities & Design Decisions

- **Strictly Read-Only & Offline**: Zero HTTP/network dependencies. Never writes sidecar files (`-wal`, `-shm`, `-journal`, caches) inside user session stores (SQLite uses `?mode=ro`, falling back to `immutable=1` only when safe). Never reads credential/token files (`auth.json`, `.credentials.json`, `server.token`, `config.toml`).
- **23 Ready Harnesses + Live Status API**: Supports `qoder-cn`, `qoder`, `codebuddy-cn`, `kimi-code`, `kiro`, `zcode`, `codearts-agent`, `workbuddy`, `workbuddy-cn`, `codex`, `deepseek`, `claude-code`, `cline`, `grok-build`, `antigravity`, `antigravity-cli`, `minimax-code`, `cursor`, `pi`, `omp`, `opencode`, `gemini-cli`, and `qwen`. `fms_core::live::scan_live` + `fms_core::cache::FileStampCache` provide bounded, WAL-aware polling and protocol-level live signal detection (see [docs/live-status.md](docs/live-status.md)).
- **Pure-Rust Zstd**: Uses `ruzstd` (`fms_core::zstd_io`) with zero C dependencies or external `zstd` CLI requirement.
- **Native Rust Diagnostics**: `fms doctor --json` emits Rust-native `runtime`, `platform`, and `zstd` fields.
- **Edge-Case Fixes**:
  - `fms resume` rejects `--json` combined with `--exec` (exit code 2).
  - `fms latest <query>` ranks all matches by `updated` descending before applying `--limit`.

## Workspace Layout

- `crates/fms-core/`: Domain models, search/ranking, service orchestration, rendering, read-only SQLite / `ruzstd`, WAL-aware LRU cache (`cache`), live status scanner (`live`), diagnostics/fingerprinting, harness descriptors (`registry`), and all 23 harness adapters.
- `crates/fms-mcp/`: JSON-RPC 2.0 MCP stdio server exposing 7 read-only tools.
- `crates/fms-cli/`: `fms` CLI binary, `find-my-session` standalone MCP binary, smoke/readonly/MCP tests, and automated Python-vs-Rust differential tests.
- `skills/find-my-session/`: Agent Skill (`SKILL.md`, `scripts/fms`, and `references/`).
- `docs/`: [Implementation guide](docs/implementation-guide.md), [Live status spec](docs/live-status.md), [JSON output contract](docs/json-output.md), [MCP contract](docs/mcp.md), and per-harness references.

## Build & Verify

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
