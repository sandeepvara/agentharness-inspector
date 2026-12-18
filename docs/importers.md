# Native Log Importers (Claude Code & OpenAI Codex)

Starting in **Rust CLI v0.5.0**, `agentharness import` converts real-world **Claude Code** and **OpenAI Codex** session logs directly into the normalized AgentHarness trace schema (`schema_version: "1.0"`) so you can run `inspect`, `check`, and `advise` on your actual agent sessions with zero custom glue scripts.

## Quick start

```bash
# Auto-detect Claude Code or Codex log format (default: --source auto)
agentharness import ~/.claude/projects/<project>/<session>.jsonl -o trace.json

# Or specify the source explicitly
agentharness import --source claude-code examples/imports/claude_code_session.jsonl -o claude_trace.json
agentharness import --source codex examples/imports/codex_rollout_session.jsonl -o codex_trace.json

# Analyze, enforce CI budgets, and generate agent rules
agentharness inspect claude_trace.json
agentharness check claude_trace.json --max-cost 0.50 --max-duplicate-calls 2
agentharness advise claude_trace.json --target agents-md
```

Omit `--output` (`-o`) to print normalized JSON to `stdout` (non-fatal warnings, such as skipped malformed lines or redacted secret warnings, are always printed to `stderr` so `stdout` stays valid machine-readable JSON).

> **Overwrite protection:** `agentharness import -o <file>` refuses to overwrite an existing file and exits with code `2`.

## Supported formats

Both **JSONL** (streamed line-by-line) and **JSON** (array or object container) inputs are supported.

### 1. Claude Code (`--source claude-code`)

Supports session logs from `~/.claude/projects/<project>/<session>.jsonl` and JSON exports containing `user`, `assistant`, `system`, `summary`, and `progress` records.

- **Streaming deduplication (no double-counting):** Claude Code frequently writes multiple JSONL lines sharing the same `message.id` or `requestId` (e.g., an initial text chunk followed by a `tool_use` chunk, each carrying partial or updated `usage`). `agentharness import` groups assistant chunks by `message.id` (falling back to `requestId`) and takes the highest/final usage values for that turn rather than summing chunks.
- **Anthropic token mapping:**
  In Anthropic API responses, `usage.input_tokens` excludes cached prompt tokens. To align with AgentHarness's normalized schema (where `cached_input_tokens <= input_tokens`):
  - `input_tokens` (normalized) = `usage.input_tokens + cache_read_input_tokens + cache_creation_input_tokens`
  - `cached_input_tokens` = `usage.cache_read_input_tokens` (set only when reported)
  - `output_tokens` = `usage.output_tokens`
- **Tool pairing & retries:** Every `tool_use` block is paired with its matching `tool_result` block via `tool_use_id` so tool failures (`is_error: true`), retries after errors, and tool latency are accurately preserved.

### 2. OpenAI Codex (`--source codex`)

Supports both Codex session formats automatically:

1. **Codex CLI rollout JSONL** (`~/.codex/sessions/**/rollout-*.jsonl`):
   - `session_meta`, `turn_context`, `event_msg` (`token_count`), and `response_item` (`function_call`, `custom_tool_call`, `function_call_output`, `custom_tool_call_output`).
   - **Cumulative anti-double-counting:** Codex rollout `token_count` events carry both `last_token_usage` (per-turn) and `total_token_usage` (cumulative), and may emit identical `total_token_usage` snapshots back-to-back. The importer:
     1. Skips repeated identical `total_token_usage` snapshots.
     2. Uses `last_token_usage` when present.
     3. Computes the non-negative delta from the previous `total_token_usage` when `last_token_usage` is absent.
     4. Never sums cumulative `total_token_usage` across events.
2. **`codex exec --json` event streams**:
   - `thread.started`, `turn.started`, `item.started` / `item.completed` (`command_execution`, `mcp_tool_call`, `file_change`), `turn.completed`, and `turn.failed`.

### Missing usage metrics

If a turn has no token usage recorded in the source log, the importer leaves `input_tokens` and `output_tokens` unset—it **never fabricates zeros** for missing usage data.

## Privacy-first design (default)

Agent session logs often contain proprietary source code, internal URLs, prompts, file contents, and credentials. `agentharness import` operates in **strict privacy-first mode**:

- **Raw text omitted:** User prompts, assistant prose, reasoning text, raw file contents, patches/diffs, and raw tool outputs are stripped and never written to the normalized trace.
- **Minimal diagnostic tool metadata:**
  - File tools retain only a home-directory-sanitized `path` (e.g., `/Users/alice/repo/src/auth.py` -> `~/repo/src/auth.py`), safe line-range bounds (`offset`, `limit`), and a deterministic 12-hex-char FNV-1a `args_hash` of the raw arguments so duplicate calls and repeated edits to the same file are still detected accurately.
  - Shell tools retain only the base executable name (e.g., `pytest`, `cargo`, `git`) and `args_hash`—never inline flags, URLs, or environment variables.
- **Secret scanning before stripping:** Raw imported payloads are scanned with `secrets_scan` before stripping. If a likely API key, token, or private key header is spotted in the raw log, a **redacted** warning is printed to `stderr` (never the raw secret), and the raw secret is excluded from the normalized output.

## Malformed & partially corrupted logs

If a JSONL log contains truncated or non-object lines (for example, after an abrupt crash), `agentharness import` skips the corrupted lines, prints a safe warning with the line number to `stderr` (without echoing raw line contents), and normalizes the remaining valid records. Exit code `2` is returned only when the file cannot be read, the format cannot be detected, or zero valid events exist.
