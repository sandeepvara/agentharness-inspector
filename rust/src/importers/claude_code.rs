//! Native privacy-first importer for Claude Code session logs (JSONL / JSON).
//!
//! Handles Claude Code records from `~/.claude/projects/<project>/<session>.jsonl`
//! as well as JSON array/object exports:
//! - Deduplicates streaming/partial assistant chunks sharing the same `message.id`
//!   or `requestId` so tokens are NEVER double-counted.
//! - Maps Anthropic API usage fields accurately:
//!   `input_tokens` (normalized) = `usage.input_tokens + cache_read_input_tokens + cache_creation_input_tokens`
//!   `cached_input_tokens` = `usage.cache_read_input_tokens` (when present).
//! - Pairs `tool_use` blocks with `tool_result` blocks via `tool_use_id` to track
//!   tool errors, retries, and latency.
//! - Scans raw prompts, responses, tool arguments, and tool outputs for secrets
//!   BEFORE stripping them, emitting only redacted warnings.

use crate::importers::privacy::{sanitize_error_summary, sanitize_tool_args, scan_raw_value};
use crate::importers::{ImportError, ImportOutput, ParsedRecord};
use crate::secrets_scan::SecretFinding;
use crate::trace::{SCHEMA_VERSION, parse_iso8601_ms};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

#[derive(Default, Clone, Copy)]
struct ClaudeUsage {
    has_any: bool,
    raw_input: u64,
    cache_read: Option<u64>,
    cache_creation: u64,
    output: Option<u64>,
}

impl ClaudeUsage {
    fn from_value(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let raw_in = obj.get("input_tokens").and_then(Value::as_u64);
        let cache_read = obj.get("cache_read_input_tokens").and_then(Value::as_u64);
        let cache_creation = obj
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64);
        let output = obj.get("output_tokens").and_then(Value::as_u64);

        if raw_in.is_none() && cache_read.is_none() && cache_creation.is_none() && output.is_none()
        {
            return None;
        }
        Some(Self {
            has_any: true,
            raw_input: raw_in.unwrap_or(0),
            cache_read,
            cache_creation: cache_creation.unwrap_or(0),
            output,
        })
    }

    fn merge(&mut self, other: Self) {
        if !other.has_any {
            return;
        }
        self.has_any = true;
        self.raw_input = self.raw_input.max(other.raw_input);
        self.cache_creation = self.cache_creation.max(other.cache_creation);
        self.cache_read = match (self.cache_read, other.cache_read) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        self.output = match (self.output, other.output) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
    }

    fn total_input(&self) -> u64 {
        self.raw_input
            .saturating_add(self.cache_read.unwrap_or(0))
            .saturating_add(self.cache_creation)
    }
}

struct PendingStep {
    step_type: &'static str,
    status: String,
    latency_ms: f64,
    timestamp: Option<String>,
    timestamp_ms: Option<i64>,
    usage: ClaudeUsage,
    tool_name: Option<String>,
    tool_args: Option<Value>,
    tool_call_id: Option<String>,
    error_message: Option<String>,
}

fn extract_result_error_text(content: Option<&Value>) -> Option<String> {
    let val = content?;
    match val {
        Value::String(s) => Some(s.clone()),
        Value::Array(arr) => {
            for item in arr {
                if let Some(t) = item.get("text").and_then(Value::as_str)
                    && !t.trim().is_empty()
                {
                    return Some(t.to_string());
                }
            }
            None
        }
        Value::Object(map) => map
            .get("text")
            .or_else(|| map.get("error"))
            .or_else(|| map.get("message"))
            .and_then(Value::as_str)
            .map(ToString::to_string),
        _ => None,
    }
}

pub fn import_records(
    records: &[ParsedRecord],
    fallback_run_id: &str,
    skipped_lines: usize,
    mut warnings: Vec<String>,
) -> Result<ImportOutput, ImportError> {
    let mut run_id: Option<String> = None;
    let mut model: Option<String> = None;
    let mut started_at: Option<(i64, String)> = None;
    let mut ended_at: Option<(i64, String)> = None;
    let mut prev_ts_ms: Option<i64> = None;

    let mut steps: Vec<PendingStep> = Vec::new();
    let mut llm_step_by_turn_key: HashMap<String, usize> = HashMap::new();
    let mut seen_tool_ids: HashSet<String> = HashSet::new();
    let mut tool_step_by_id: HashMap<String, usize> = HashMap::new();

    let mut secret_findings: Vec<SecretFinding> = Vec::new();
    let mut secret_seen: HashSet<(String, &'static str, usize)> = HashSet::new();

    for rec in records {
        let Some(obj) = rec.value.as_object() else {
            continue;
        };

        // Session ID
        if run_id.is_none()
            && let Some(sid) = obj
                .get("sessionId")
                .or_else(|| obj.get("session_id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        {
            run_id = Some(sid.to_string());
        }

        // Timestamp tracking
        let ts_str = obj
            .get("timestamp")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let ts_ms = obj
            .get("timestamp")
            .and_then(|v| parse_iso8601_ms(Some(v), "timestamp").ok().flatten());
        if let (Some(ms), Some(raw_ts)) = (ts_ms, ts_str.as_ref()) {
            if started_at.as_ref().is_none_or(|(s, _)| ms < *s) {
                started_at = Some((ms, raw_ts.clone()));
            }
            if ended_at.as_ref().is_none_or(|(e, _)| ms > *e) {
                ended_at = Some((ms, raw_ts.clone()));
            }
        }

        let rec_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
        let msg_obj = obj.get("message").and_then(Value::as_object);
        let role = msg_obj
            .and_then(|m| m.get("role"))
            .and_then(Value::as_str)
            .unwrap_or(rec_type);

        // Scan raw record content for secrets BEFORE stripping prompts/outputs
        let loc = format!("record {}", rec.line_number);
        if let Some(m) = msg_obj
            && let Some(content) = m.get("content")
        {
            scan_raw_value(content, &loc, &mut secret_findings, &mut secret_seen);
        } else if let Some(content) = obj.get("content") {
            scan_raw_value(content, &loc, &mut secret_findings, &mut secret_seen);
        }

        if role == "assistant" {
            let msg = msg_obj.unwrap_or(obj);
            if model.is_none()
                && let Some(m) = msg
                    .get("model")
                    .or_else(|| obj.get("model"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            {
                model = Some(m.to_string());
            }

            let usage = msg
                .get("usage")
                .or_else(|| obj.get("usage"))
                .and_then(ClaudeUsage::from_value);

            // Deduplicate streaming/chunked assistant entries by message.id or requestId
            let turn_key = msg
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    obj.get("requestId")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                })
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("line:{}", rec.line_number));

            if let Some(&existing_idx) = llm_step_by_turn_key.get(&turn_key) {
                if let Some(u) = usage {
                    steps[existing_idx].usage.merge(u);
                }
            } else {
                let latency_ms = match (prev_ts_ms, ts_ms) {
                    (Some(p), Some(c)) if c >= p => (c - p) as f64,
                    _ => 0.0,
                };
                let idx = steps.len();
                steps.push(PendingStep {
                    step_type: "llm_call",
                    status: "ok".to_string(),
                    latency_ms,
                    timestamp: ts_str.clone(),
                    timestamp_ms: ts_ms,
                    usage: usage.unwrap_or_default(),
                    tool_name: None,
                    tool_args: None,
                    tool_call_id: None,
                    error_message: None,
                });
                llm_step_by_turn_key.insert(turn_key, idx);
            }

            // Extract tool_use blocks (never retaining assistant prose or raw tool inputs)
            if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
                for block in blocks {
                    let Some(bobj) = block.as_object() else {
                        continue;
                    };
                    if bobj.get("type").and_then(Value::as_str) != Some("tool_use") {
                        continue;
                    }
                    let tool_id = bobj
                        .get("id")
                        .and_then(Value::as_str)
                        .map(ToString::to_string);
                    if let Some(ref tid) = tool_id
                        && !seen_tool_ids.insert(tid.clone())
                    {
                        continue;
                    }
                    let tool_name = bobj
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("unknown_tool")
                        .to_string();
                    let raw_input = bobj.get("input").unwrap_or(&Value::Null);
                    let safe_args = sanitize_tool_args(&tool_name, raw_input);

                    let step_idx = steps.len();
                    steps.push(PendingStep {
                        step_type: "tool_call",
                        status: "ok".to_string(),
                        latency_ms: 0.0,
                        timestamp: ts_str.clone(),
                        timestamp_ms: ts_ms,
                        usage: ClaudeUsage::default(),
                        tool_name: Some(tool_name),
                        tool_args: Some(safe_args),
                        tool_call_id: tool_id.clone(),
                        error_message: None,
                    });
                    if let Some(tid) = tool_id {
                        tool_step_by_id.insert(tid, step_idx);
                    }
                }
            }
        } else if role == "user" {
            // Pair tool_result blocks back to their tool_use step; omit raw user prompts/outputs
            let msg = msg_obj.unwrap_or(obj);
            if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
                for block in blocks {
                    let Some(bobj) = block.as_object() else {
                        continue;
                    };
                    if bobj.get("type").and_then(Value::as_str) != Some("tool_result") {
                        continue;
                    }
                    let Some(use_id) = bobj.get("tool_use_id").and_then(Value::as_str) else {
                        continue;
                    };
                    if let Some(&step_idx) = tool_step_by_id.get(use_id) {
                        let is_err = bobj
                            .get("is_error")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        if is_err {
                            steps[step_idx].status = "error".to_string();
                            let raw_err = extract_result_error_text(bobj.get("content"));
                            steps[step_idx].error_message =
                                Some(sanitize_error_summary(raw_err.as_deref(), None));
                        }
                        if let (Some(start_ms), Some(end_ms)) =
                            (steps[step_idx].timestamp_ms, ts_ms)
                            && end_ms >= start_ms
                        {
                            steps[step_idx].latency_ms = (end_ms - start_ms) as f64;
                        }
                    }
                }
            }
        }

        if ts_ms.is_some() {
            prev_ts_ms = ts_ms;
        }
    }

    if steps.is_empty() {
        return Err(ImportError::Empty(
            "No Claude Code assistant turns or tool calls were found in the input log".to_string(),
        ));
    }

    let step_values: Vec<Value> = steps
        .into_iter()
        .enumerate()
        .map(|(i, s)| {
            let mut m = Map::new();
            m.insert("index".to_string(), json!(i));
            m.insert("type".to_string(), json!(s.step_type));
            m.insert("status".to_string(), json!(s.status));
            m.insert("latency_ms".to_string(), json!(s.latency_ms));
            if let Some(ts) = s.timestamp {
                m.insert("timestamp".to_string(), json!(ts));
            }
            if s.step_type == "llm_call" && s.usage.has_any {
                m.insert("input_tokens".to_string(), json!(s.usage.total_input()));
                if let Some(out) = s.usage.output {
                    m.insert("output_tokens".to_string(), json!(out));
                }
                if let Some(cached) = s.usage.cache_read {
                    m.insert("cached_input_tokens".to_string(), json!(cached));
                }
            }
            if let Some(name) = s.tool_name {
                m.insert("tool_name".to_string(), json!(name));
            }
            if let Some(args) = s.tool_args {
                m.insert("tool_args".to_string(), args);
            }
            if let Some(cid) = s.tool_call_id {
                m.insert("tool_call_id".to_string(), json!(cid));
            }
            if let Some(err) = s.error_message {
                m.insert("error_message".to_string(), json!(err));
            }
            Value::Object(m)
        })
        .collect();

    for f in &secret_findings {
        warnings.push(format!(
            "Possible secret detected in raw input ({}) at {}: {}. Stripped from normalized output.",
            f.pattern, f.location, f.redacted
        ));
    }

    let mut trace = Map::new();
    trace.insert("schema_version".to_string(), json!(SCHEMA_VERSION));
    trace.insert(
        "run_id".to_string(),
        json!(run_id.unwrap_or_else(|| fallback_run_id.to_string())),
    );
    trace.insert(
        "model".to_string(),
        json!(model.unwrap_or_else(|| "unknown".to_string())),
    );
    trace.insert("provider".to_string(), json!("anthropic"));
    if let Some((_, ts)) = started_at {
        trace.insert("started_at".to_string(), json!(ts));
    }
    if let Some((_, ts)) = ended_at {
        trace.insert("ended_at".to_string(), json!(ts));
    }
    trace.insert("synthetic".to_string(), json!(false));
    trace.insert(
        "notes".to_string(),
        json!(format!(
            "Imported from Claude Code session log (privacy-first: raw prompts, responses, and tool outputs omitted; {} malformed line(s) skipped; {} secret warning(s) redacted).",
            skipped_lines,
            secret_findings.len()
        )),
    );
    trace.insert(
        "import_metadata".to_string(),
        json!({
            "source": "claude-code",
            "privacy_mode": "strict",
            "records_read": records.len(),
            "skipped_lines": skipped_lines,
            "secret_warnings_count": secret_findings.len(),
        }),
    );
    trace.insert("steps".to_string(), Value::Array(step_values));

    Ok(ImportOutput {
        source: "claude-code".to_string(),
        trace_json: Value::Object(trace),
        warnings,
        secret_findings,
        skipped_lines,
        records_read: records.len(),
    })
}
