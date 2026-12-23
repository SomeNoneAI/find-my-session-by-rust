# Live Status & Watch Specification

> Language-neutral, UI-neutral contract for read-only live session state scanning across harnesses.
> Designed for `find-my-session-by-rust` (`fms_core::live`) and future alignment in `find-my-session` (`fms_ui`).

## 1. Scope & Safety Invariants

1. **Strictly Read-Only & Offline**: Live scanning reads only local transcripts, metadata files, and SQLite databases (`mode=ro`, falling back to `immutable=1` only when no non-empty `-wal` exists). It never executes harness CLIs, never sends HTTP requests, and never writes sidecar files or caches inside user stores.
2. **Credential Guard**: Sensitive credential files (`auth.json`, `.credentials.json`, `server.token`, `config.toml`, `credentials`, or anything under `/credentials/`) MUST NEVER be read or returned in `detail_log`.
3. **Bounded I/O for High-Frequency Polling**:
   - SQLite-backed stores use WAL-aware file stamps (`(mtime, len, wal_mtime, wal_len)`) and bounded LRU caches (`max_entries = 256`).
   - Listing is truncated to `max_sessions_per_harness` (default `80`) **by recency before** deep tail inspection.
   - Tail reads are bounded (`16 KiB`–`64 KiB`), except targeted backward chunked scans (such as Codex turn-lifecycle detection with a `512 KiB` chunk size and `32 MiB` scan cap).
4. **No Fabricated Interactions**: Never synthesize fake `yes/no` prompt options or coerce plain assistant text into `ask_user` / `approval` when no real protocol signal exists.

---

## 2. Core Data Model

### 2.1 `LivePhase` (`snake_case`)

Coarse-grained lifecycle state derived from on-disk signals (before OS process-liveness overlay by the host application):

| Value | Meaning |
| --- | --- |
| `running` | Session is actively mid-turn or executing an open tool call. |
| `action` | Session is blocked waiting on an explicit user question/choice (`AskUser`). |
| `waiting` | Session is waiting on a permission/approval gate (`Approval`) or paused between turns with an active host. |
| `halted` | Session stopped abnormally (unclosed turn/error) or appears stalled past the active window. |
| `done` | Last observed turn completed cleanly or session is idle with no pending interaction. |
| `unknown` | Insufficient signal (e.g. empty or metadata-only store without turn events). |

> **OS Liveness Separation**: `fms-core` stays pure filesystem/SQLite read-only and emits disk-derived `phase`, `unfinished`, `pid`, and `last_activity_at_ms`. Host UIs (such as `UniCtrl` or `fms-ui`) combine these with OS process checks (`kill(pid, 0)` / process snapshots) and stall thresholds (e.g. 10m idle / 30m active tool) to refine `running` vs `halted`.

### 2.2 `LiveSignalKind` (`snake_case`)

| Value | Description |
| --- | --- |
| `ask_user` | Unanswered structured user prompt/questionnaire (`question`, `options`). |
| `approval` | Pending permission or approval request (`message`). |
| `tool_running` | An open tool invocation without a matching completion/output (`tool_name`). |
| `assistant_idle` | Assistant produced a visible reply and finished the current output without a closing `result` record (`summary`). |
| `turn_complete` | Explicit turn completion / idle marker (`summary`, `turn_id`). |
| `user_prompt` | Latest record is a submitted user prompt awaiting assistant response (`summary`). |
| `error` | Explicit turn/step/API error or killed cascade (`summary`). |
| `unknown` | No conclusive signal in the inspected window. |

### 2.3 JSON / Struct Schema

```json
{
  "scanned_at_ms": 1766476800000,
  "harnesses": [
    {
      "harness": "codex",
      "display_name": "Codex",
      "default_form": "cli",
      "installed": true,
      "error": null,
      "sessions": [
        {
          "harness": "codex",
          "session_id": "c0de0001-...",
          "ref_id": "",
          "path": "/path/to/rollout.jsonl",
          "cwd": "/path/to/project",
          "title": "Fix WAL stamp cache",
          "variants": "desktop, ide, cli",
          "entrypoint": "desktop",
          "form": "gui",
          "updated_at_ms": 1766476795000,
          "last_activity_at_ms": 1766476798000,
          "archived": false,
          "unfinished": true,
          "signal": {
            "kind": "tool_running",
            "tool_name": "exec_command",
            "question": null,
            "options": [],
            "message": null,
            "summary": null,
            "turn_id": "turn_12"
          },
          "phase": "running",
          "has_pending_approval": false,
          "pid": null,
          "detail_log": "...",
          "resume_argv": ["codex", "resume", "c0de0001-..."],
          "meta": {
            "run_status": null,
            "not_fully_idle": false,
            "killed": false,
            "originator": "Codex Desktop",
            "cli_version": "0.1.0"
          }
        }
      ]
    }
  ]
}
```

---

## 3. Tiered Accuracy Contract

### Tier 1 (Protocol-Rich Adapters)

1. **`claude-code`**:
   - Reads `~/.claude/sessions/<pid>.json` (preserving `pid`, `cwd`, `startedAt`, `title`) plus recent `projects/*/*.jsonl` sessions.
   - Scans 48 KiB tail for `result` (`is_error`), paired `tool_use` / `tool_result` by `id` (`AskUserQuestion` -> `ask_user`, `ExitPlanMode` / `*permission*` -> `approval`, other open tool -> `tool_running`), assistant text, and user prompts.
2. **`codex`** (Desktop, IDE, and CLI):
   - Reads `state_5.sqlite` (falling back when `originator` column is missing, or to rollout discovery when DB is absent), filtering `archived = 0` unless `include_archived = true` and excluding subagents.
   - Derives `form` (`gui` when `originator` is `Codex Desktop` / `ide`, else `cli`).
   - Uses backward chunked scanning (`512 KiB` chunks, `32 MiB` cap, cross-chunk line carry, skipping `>4 KiB` non-lifecycle lines) to locate the last `event_msg` (`task_started` / `task_complete` / `turn_aborted`), plus `16 KiB` tail pairing `custom_tool_call` / `function_call` with `*_output` by `call_id`.
   - Only recognizes protocol-level `approval` / `ask_user` items — never scans prose for permission keywords.
3. **`antigravity` & `antigravity-cli`**:
   - Reads `conversation_summaries.db` (filtered by `app_data_dir` when present, excluding nested `parent_conversation_id` / `nesting_depth > 0` and archived FTS rows unless `include_archived`).
   - Best-effort reads top-24 `conversations/<id>.db` for `last_step_type`, `last_step_status`, `last_step_has_permissions`, `last_step_has_error` (single DB open failure never fails the list).
   - **Idle Gate**: When `run_status == "CASCADE_RUN_STATUS_IDLE"` and `not_fully_idle == false`, historical `transcript.jsonl` tail heuristics MUST NOT override the idle state into `ask_user` or `approval`.
4. **`grok-build`**:
   - Ranks `sessions/<encoded-cwd>/<id>/summary.json` by mtime descending before truncation.
   - Excludes `hidden`, `headless`, `subagent*`, and non-fork/worktree `parent_session_id` sessions; pairs `active_sessions.json` `pid`; parses `16 KiB` `updates.jsonl` tail (`tool_call`, `tool_call_update`, `turn_completed`, `request_permission`, `agent_message_chunk`).
5. **`kimi-code`**:
   - Merges `session_index.jsonl` (deduplicated keeping latest) and `sessions/*/*/agents/main/wire.jsonl`; excludes `state.json.archived == true` unless `include_archived`; ranks by `max(wire_mtime, state_mtime)` descending before truncation.
   - Streams `wire.jsonl` with early exit to verify substantive conversation events; parses `16 KiB` tail pairing `tool.call` / `tool.result` by `toolCallId`, `permission.request`, and real wire event timestamps (preferring wire timestamp/mtime over stale `state.updatedAt`).
6. **`opencode`**:
   - Reads `opencode.db` (`session_v2` preferred over `session`, `parent_id IS NULL`), ordered by `time_updated DESC`, and inspects latest `message` / `part` rows on recent sessions to detect open turns or pending tool calls.

### Tier 2 (Baseline Adapters — All Remaining Harnesses)

- Checks `home().is_dir()` for `installed`.
- Calls `iter_session_paths()`, truncates to `max_sessions_per_harness` **before** calling `summarize()`, filters `archived` (unless `include_archived`).
- For sessions updated within `active_window_ms` (or the top few recent sessions when `include_detail_log` is true), builds a bounded `detail_log` and conservative `Done` / `Running` / `Unknown` state without synthesizing false-positive approvals or questions.
