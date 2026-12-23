# Kiro desktop (`kiro`)

| | |
| --- | --- |
| Status | Implemented · Verified |
| Adapter | `core/fms_lib/harnesses/kiro.py` |
| Harness | `kiro` |
| Aliases | `kiro`, `kiro-desktop` |
| Variant | `desktop` |
| Store | `~/.kiro/sessions` |
| Home override | `FMS_KIRO_HOME` |
| Verified | Kiro `1.6.32`, kiroAgent `1.1.1307`, macOS, 2026-12-04 |

Only the Kiro desktop app is advertised. A Kiro CLI was not verified and is not assumed to share this store or ref namespace. Linux is expected to use the same home-relative layout; Linux and Windows stores remain unverified.

## Live verification

The live store had six top-level sessions, all readable with zero skipped. `search`, `latest`, metadata-only listing, `show`, deep search, prompt count, oldest/newest prompt paging, `doctor`, and `stats` were exercised. Default and `--include-archived` searches both returned six sessions; no archived session was observed. A separately selected live session had three human prompts and a usable digest. A deep-only error string matched one session without leaking into another. Hashes and mtimes of all 161 files under the session store were unchanged afterwards.

The fixture adds compaction, subagent records, external tool outputs, malformed metadata, a partially written final line, epoch-millisecond timestamps, ambiguous refs, and a large transcript. No live compaction or archived record was observed, so those behaviors are explicitly fixture-backed rather than live-verified.

## Layout

```text
~/.kiro/
  sessions/
    <workspace-hash>/
      .index/index.json                  # cache; ignored
      sess_<session-uuid>/
        session.json                     # authoritative metadata and source path
        messages.jsonl                   # event stream; absent for a new session
        sub-executions/<execution>.jsonl # child execution logs; ignored
        tool-outputs/                    # externalized tool output; ignored
        snapshots/                       # file snapshots; ignored
  session-index/<workspace-hash>.jsonl   # add-op index; ignored
```

`session.json` is always the candidate and the digest's `source:` path. A sibling `messages.jsonl` path is also accepted by `show` and `prompts`. A session with only `session.json` still lists with its stored title and metadata, with size and turn count zero. The adapter scans session directories directly rather than trusting either index, which may be stale.

`FMS_KIRO_HOME` relocates the whole `.kiro` home for synthetic tests. There is no application-database override because this adapter reads no database.

## Metadata

| `session.json` field | Use |
| --- | --- |
| `id` | Stored raw id; the directory name is used for path resolution |
| `title` | Preferred title unless empty or generic |
| `workspacePaths`, `rootPaths` | First non-empty workspace path becomes cwd |
| `createdAt`, `lastModifiedAt` | Started and updated times |
| `modelId` | Model |
| `schemaVersion` | Reported as the session-format version |
| `status` | Runtime state only; never interpreted as archive state |

The displayed session id removes the shared `sess_` prefix, so refs look like `kiro:e71a0001`. Prefix lookup accepts both that UUID and the raw `sess_…` form. `session.json` size is not used; `size_bytes` is the JSONL size, or zero when no JSONL exists.

## Event stream

Each JSONL row is an envelope with `id`, `timestamp`, and `payload`; `payload.type` selects the record semantics. ISO 8601 timestamps are normalized to UTC. Epoch seconds/milliseconds and a partially written final line are handled defensively, although the observed live records used complete ISO rows.

| Payload type | Fields and handling |
| --- | --- |
| `user` | String `content`; the only human-prompt source. `documents` and `images` are ignored |
| `assistant` | String `content`, `operationType`; `Reasoning` is ignored and visible operations such as `Say` are retained |
| `tool_call` | `toolName`, `args`; counts, recent tools, short details, and edit paths |
| `tool_result` | Available to deep search only; never a prompt or assistant turn |
| `agent_note` | Injected notes are ignored, except a recognized compaction system note |
| `sub_agent_start`, `sub_agent_complete` | Sidechain metadata only; prompts and responses never join the parent turns |
| `session_metadata` | `key: displayError` preserves `value.message` and `errorType` as an API error |
| `usage_summary` | Credit usage is observed but is not token or USD usage |
| `tombstone` | Summarization bookkeeping; ignored |
| `turn_start`, `turn_end`, `session_start`, `session_event`, `pending_interaction`, `interaction_resolved`, `steering_inclusion` | Control, injected, or interaction records; never prompts |

Compaction uses an `agent_note` whose content starts with `[SYSTEM NOTE: This conversation was summarized to fit into the context window. Below is the structured output of that summarization.]`. The latest such note becomes `compact_summary`; it never becomes a prompt. This marker is present in Kiro `1.6.32`'s bundled session code and covered by the synthetic fixture, but was not present in the observed live sessions.

Tool arguments are data only and are never executed. `fs_write`, `str_replace`, and `delete_file` contribute edited/deleted file paths. Shell commands and file contents are not run or rendered as attachments.

## Prompts and title selection

`iter_prompts` accepts only `payload.type == "user"` with non-empty string content after removing system-reminder and command wrappers. It yields every such prompt once, in transcript order, without a character cap. Generic prompts such as `继续` remain in the listing. Tool results, subagent prompts/responses, session-start content, steering, context notes, interaction records, reasoning, usage, and compaction never become prompts.

A stored non-generic title wins. Otherwise the title comes from the latest meaningful prompt, then the first; an id is the final fallback. The summary reads the first 2 MiB/400 records and a 1.5 MiB tail, widening the tail to 4 MiB when necessary to find the latest prompt.

## Digest and deep search

`load` streams `messages.jsonl` once and retains at most 50 exchanges, 20 recent tools, three assistant blocks per exchange, and 30 edited paths. It collects visible assistant text, tools, edits, the latest compaction summary, and `displayError` API failures. No structured todo store was observed, so `todos` stays empty rather than inferring tasks from snapshots or Markdown files.

`--deep` scans only the selected session's `session.json` and `messages.jsonl`, with token state shared across both files. It never scans another session, `.index`, `session-index`, `sub-executions`, `tool-outputs`, or `snapshots`. Thus inline tool results are searchable but externalized attachments are deliberately excluded.

## Archive, deletion, usage, and resume

No archive field or separate archive database was observed in Kiro `1.6.32`; the exposed session-tree action is **Delete Session**. `SessionSummary.archived` is therefore always `False`, and `--include-archived` is currently a no-op. Deleted session directories cannot be recovered by this read-only tool. Do not infer archive state from `status: idle` or transcript content.

The event stream records credits in `usage_summary.promptTurnSummaries` and context percentages in `session_metadata`. These are not token counts or USD costs, so `fms stats` intentionally reports no recorded usage instead of treating credits as money.

No Kiro CLI resume command was verified. `fms resume` therefore keeps the shared handoff-digest fallback and does not invent a command.

## Gaps and drift risks

- Only the desktop app on macOS was verified. Other platforms and any CLI edition are unverified.
- Compaction, archive behavior, and rich error/tool variants beyond the observed records may change; compaction parsing is fixture-backed.
- External tool-output files, documents, images, snapshots, and sub-execution logs are ignored by design.
- No structured todos, token totals, cost totals, or verified resume command are available.
- Missing metadata makes a candidate unreadable; missing JSONL is valid metadata-only state. Invalid JSONL rows are skipped individually.

## Verification recipe

```bash
python3 -c 'import sys; sys.path.insert(0,"tests"); from pathlib import Path; from kiro_fixture import build_kiro_home; build_kiro_home(Path("tmp/kiro-home"))'
export FMS_KIRO_HOME="$PWD/tmp/kiro-home"
skills/find-my-session/scripts/fms harnesses
skills/find-my-session/scripts/fms search --harness kiro --limit 0
skills/find-my-session/scripts/fms latest --harness kiro
skills/find-my-session/scripts/fms search --harness kiro --include-archived
skills/find-my-session/scripts/fms search --harness kiro --deep synthetic-tool-output-only-needle
skills/find-my-session/scripts/fms show kiro:e71a0001 --messages 3
skills/find-my-session/scripts/fms prompts kiro:e71a0001 --count
skills/find-my-session/scripts/fms prompts kiro:e71a0001 --limit 2
skills/find-my-session/scripts/fms prompts kiro:e71a0001 --order newest --limit 2
skills/find-my-session/scripts/fms doctor --harness kiro --fingerprint
python3 -m unittest discover -s tests -p 'test_kiro.py' -v
```

Unset `FMS_KIRO_HOME` and repeat the read-only commands against a live desktop store to re-verify compatibility. Record the app/extension versions, platform, date, aggregate counts, and any unverified gaps; never copy live prompts, paths, ids, or transcripts into the repository.
