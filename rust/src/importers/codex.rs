//! Native privacy-first importer for OpenAI Codex session logs (JSONL / JSON).
//!
//! Supports both real-world Codex log formats:
//! 1. Codex CLI rollout JSONL (`~/.codex/sessions/**/rollout-*.jsonl`):
//!    `session_meta`, `turn_context`, `event_msg` (`token_count`), `response_item`
//!    (`function_call`, `custom_tool_call`, `function_call_output`, `custom_tool_call_output`).
//! 2. `codex exec --json` event stream:
//!    `thread.started`, `turn.started`, `item.started`, `item.completed`
//!    (`command_execution`, `mcp_tool_call`, `file_change`), `turn.completed`, `turn.failed`.
//!
//! Token accounting rules:
//! - NEVER sums cumulative `total_token_usage` across events.
//! - Deduplicates repeated identical `total_token_usage` snapshots.
//! - Uses `last_token_usage` when present, or computes non-negative deltas from
//!   previous `total_token_usage` when `last_token_usage` is absent.
//! - Never fabricates missing usage fields.

use crate::importers::privacy::{
    sanitize_error_summary, sanitize_path, sanitize_tool_args, scan_raw_value,
};
use crate::importers::{ImportError, ImportOutput, ParsedRecord};
use crate::secrets_scan::SecretFinding;
use crate::trace::{SCHEMA_VERSION, parse_iso8601_ms};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UsageTuple {
    input: Option<u64>,
    output: Option<u64>,
    cached: Option<u64>,
}

impl UsageTuple {
    fn from_value(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let input = obj.get("input_tokens").and_then(Value::as_u64);
        let output = obj.get("output_tokens").and_then(Value::as_u64);
        let cached = obj.get("cached_input_tokens").and_then(Value::as_u64);
        if input.is_none() && output.is_none() && cached.is_none() {
            return None;
        }
        Some(Self {
            input,
            output,
            cached,
        })
    }

    fn delta_from(self, prev: Self) -> Self {
        let input = self
            .input
            .map(|c| c.saturating_sub(prev.input.unwrap_or(0)));
        let output = self
            .output
            .map(|c| c.saturating_sub(prev.output.unwrap_or(0)));
        let cached = self
            .cached
            .map(|c| c.saturating_sub(prev.cached.unwrap_or(0)));
        Self {
            input,
            output,
            cached,
        }
    }

    fn clamped_cached(&self) -> Option<u64> {
        match (self.cached, self.input) {
            (Some(c), Some(i)) => Some(c.min(i)),
            (Some(c), None) => Some(c),
            (None, _) => None,
        }
    }
}

struct PendingStep {
    step_type: &'static str,
    status: String,
    latency_ms: f64,
    timestamp: Option<String>,
    timestamp_ms: Option<i64>,
    usage: Option<UsageTuple>,
    tool_name: Option<String>,
    tool_args: Option<Value>,
    tool_call_id: Option<String>,
    error_message: Option<String>,
}

/// Parse Codex tool output text or JSON to determine whether the tool failed.
fn parse_codex_output_status(output: Option<&Value>) -> (bool, Option<i64>, Option<String>) {
    let Some(val) = output else {
        return (false, None, None);
    };

    if let Some(obj) = val.as_object() {
        let exit_code = obj
            .get("metadata")
            .and_then(|m| m.get("exit_code"))
            .or_else(|| obj.get("exit_code"))
            .and_then(Value::as_i64);
        let is_err = obj
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || exit_code.is_some_and(|c| c != 0)
            || matches!(
                obj.get("status").and_then(Value::as_str),
                Some("error" | "failed")
            );
        let err_msg = obj
            .get("error")
            .or_else(|| obj.get("output"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        return (is_err, exit_code, err_msg);
    }

    if let Some(s) = val.as_str() {
        // Codex rollout often encodes function_call_output as a JSON string
        if s.trim_start().starts_with('{')
            && let Ok(parsed) = serde_json::from_str::<Value>(s)
        {
            return parse_codex_output_status(Some(&parsed));
        }
        // Or plain text with "Exit code: N" header
        for line in s.lines().take(5) {
            let trimmed = line.trim();
            if let Some(rest) = trimmed
                .strip_prefix("Exit code:")
                .or_else(|| trimmed.strip_prefix("exit_code:"))
                && let Ok(code) = rest.trim().parse::<i64>()
            {
                return (code != 0, Some(code), Some(s.to_string()));
            }
        }
        if s.starts_with("Error:") || s.starts_with("error:") {
            return (true, None, Some(s.to_string()));
        }
    }

    (false, None, None)
}

fn parse_arguments_value(raw: Option<&Value>) -> Value {
    match raw {
        None | Some(Value::Null) => Value::Null,
        Some(Value::String(s)) => {
            if s.trim_start().starts_with('{') || s.trim_start().starts_with('[') {
                serde_json::from_str::<Value>(s).unwrap_or_else(|_| Value::String(s.clone()))
            } else {
                Value::String(s.clone())
            }
        }
        Some(other) => other.clone(),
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
    let mut provider: String = "openai".to_string();
    let mut started_at: Option<(i64, String)> = None;
    let mut ended_at: Option<(i64, String)> = None;
    let mut prev_ts_ms: Option<i64> = None;
    let mut turn_start_ms: Option<i64> = None;

    let mut steps: Vec<PendingStep> = Vec::new();
    let mut tool_step_by_call_id: HashMap<String, usize> = HashMap::new();
    let mut exec_item_step_by_id: HashMap<String, usize> = HashMap::new();
    let mut last_total_usage: Option<UsageTuple> = None;

    let mut secret_findings: Vec<SecretFinding> = Vec::new();
    let mut secret_seen: HashSet<(String, &'static str, usize)> = HashSet::new();

    for rec in records {
        let Some(obj) = rec.value.as_object() else {
            continue;
        };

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
        let loc = format!("record {}", rec.line_number);

        match rec_type {
            // ---------------- Codex CLI rollout format ----------------
            "session_meta" => {
                if let Some(payload) = obj.get("payload").and_then(Value::as_object) {
                    if run_id.is_none()
                        && let Some(id) = payload
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                    {
                        run_id = Some(id.to_string());
                    }
                    if model.is_none()
                        && let Some(m) = payload
                            .get("model")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                    {
                        model = Some(m.to_string());
                    }
                    if let Some(p) = payload
                        .get("model_provider")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        provider = p.to_string();
                    }
                    if let Some(pts) = payload.get("timestamp").and_then(Value::as_str)
                        && let Ok(Some(pms)) =
                            parse_iso8601_ms(payload.get("timestamp"), "payload.timestamp")
                        && started_at.as_ref().is_none_or(|(s, _)| pms < *s)
                    {
                        started_at = Some((pms, pts.to_string()));
                    }
                }
            }
            "turn_context" => {
                if let Some(payload) = obj.get("payload").and_then(Value::as_object)
                    && let Some(m) = payload
                        .get("model")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                {
                    model = Some(m.to_string());
                }
            }
            "event_msg" => {
                let Some(payload) = obj.get("payload").and_then(Value::as_object) else {
                    continue;
                };
                let ptype = payload.get("type").and_then(Value::as_str).unwrap_or("");
                if ptype == "token_count" {
                    let Some(info) = payload.get("info").and_then(Value::as_object) else {
                        continue;
                    };
                    let total_u = info
                        .get("total_token_usage")
                        .and_then(UsageTuple::from_value);
                    let last_u = info
                        .get("last_token_usage")
                        .and_then(UsageTuple::from_value);

                    // Deduplicate repeated identical cumulative snapshots
                    if let (Some(curr_total), Some(prev_total)) = (total_u, last_total_usage)
                        && curr_total == prev_total
                    {
                        continue;
                    }

                    let turn_usage = if let Some(lu) = last_u {
                        Some(lu)
                    } else {
                        total_u.map(|tu| match last_total_usage {
                            Some(prev) => tu.delta_from(prev),
                            None => tu,
                        })
                    };

                    if let Some(tu) = total_u {
                        last_total_usage = Some(tu);
                    }

                    if let Some(u) = turn_usage {
                        let latency_ms = match (prev_ts_ms, ts_ms) {
                            (Some(p), Some(c)) if c >= p => (c - p) as f64,
                            _ => 0.0,
                        };
                        steps.push(PendingStep {
                            step_type: "llm_call",
                            status: "ok".to_string(),
                            latency_ms,
                            timestamp: ts_str.clone(),
                            timestamp_ms: ts_ms,
                            usage: Some(u),
                            tool_name: None,
                            tool_args: None,
                            tool_call_id: None,
                            error_message: None,
                        });
                    }
                } else {
                    // Scan user_message / agent_message / reasoning for secrets; omit raw text
                    scan_raw_value(
                        &Value::Object(payload.clone()),
                        &loc,
                        &mut secret_findings,
                        &mut secret_seen,
                    );
                }
            }
            "response_item" => {
                let Some(payload) = obj.get("payload").and_then(Value::as_object) else {
                    continue;
                };
                let ptype = payload.get("type").and_then(Value::as_str).unwrap_or("");
                match ptype {
                    "function_call" | "custom_tool_call" => {
                        let raw_val = payload.get("arguments").or_else(|| payload.get("input"));
                        if let Some(rv) = raw_val {
                            scan_raw_value(rv, &loc, &mut secret_findings, &mut secret_seen);
                        }
                        let tool_name = payload
                            .get("name")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("unknown_tool")
                            .to_string();
                        let call_id = payload
                            .get("call_id")
                            .or_else(|| payload.get("id"))
                            .and_then(Value::as_str)
                            .map(ToString::to_string);
                        let parsed_args = parse_arguments_value(raw_val);
                        let safe_args = sanitize_tool_args(&tool_name, &parsed_args);

                        let idx = steps.len();
                        steps.push(PendingStep {
                            step_type: "tool_call",
                            status: "ok".to_string(),
                            latency_ms: 0.0,
                            timestamp: ts_str.clone(),
                            timestamp_ms: ts_ms,
                            usage: None,
                            tool_name: Some(tool_name),
                            tool_args: Some(safe_args),
                            tool_call_id: call_id.clone(),
                            error_message: None,
                        });
                        if let Some(cid) = call_id {
                            tool_step_by_call_id.insert(cid, idx);
                        }
                    }
                    "function_call_output" | "custom_tool_call_output" => {
                        if let Some(out) = payload.get("output") {
                            scan_raw_value(out, &loc, &mut secret_findings, &mut secret_seen);
                        }
                        let Some(cid) = payload.get("call_id").and_then(Value::as_str) else {
                            continue;
                        };
                        if let Some(&step_idx) = tool_step_by_call_id.get(cid) {
                            let (is_err, exit_code, raw_err) =
                                parse_codex_output_status(payload.get("output"));
                            if is_err {
                                steps[step_idx].status = "error".to_string();
                                steps[step_idx].error_message =
                                    Some(sanitize_error_summary(raw_err.as_deref(), exit_code));
                            }
                            if let (Some(start_ms), Some(end_ms)) =
                                (steps[step_idx].timestamp_ms, ts_ms)
                                && end_ms >= start_ms
                            {
                                steps[step_idx].latency_ms = (end_ms - start_ms) as f64;
                            }
                        }
                    }
                    _ => {
                        // message / reasoning: scan for secrets, omit raw prose
                        if let Some(content) = payload.get("content") {
                            scan_raw_value(content, &loc, &mut secret_findings, &mut secret_seen);
                        }
                    }
                }
            }

            // ---------------- codex exec --json format ----------------
            "thread.started" => {
                if run_id.is_none()
                    && let Some(tid) = obj
                        .get("thread_id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                {
                    run_id = Some(tid.to_string());
                }
                if model.is_none()
                    && let Some(m) = obj
                        .get("model")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                {
                    model = Some(m.to_string());
                }
            }
            "turn.started" => {
                turn_start_ms = ts_ms;
            }
            "item.started" | "item.completed" => {
                let Some(item) = obj.get("item").and_then(Value::as_object) else {
                    continue;
                };
                scan_raw_value(
                    &Value::Object(item.clone()),
                    &loc,
                    &mut secret_findings,
                    &mut secret_seen,
                );
                let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
                let item_id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);

                match item_type {
                    "command_execution" => {
                        let cmd = item.get("command").cloned().unwrap_or(Value::Null);
                        let safe_args =
                            sanitize_tool_args("command_execution", &json!({ "command": cmd }));
                        let exit_code = item.get("exit_code").and_then(Value::as_i64);
                        let is_err = exit_code.is_some_and(|c| c != 0)
                            || item.get("status").and_then(Value::as_str) == Some("failed");
                        let err_msg = if is_err {
                            Some(sanitize_error_summary(
                                item.get("aggregated_output").and_then(Value::as_str),
                                exit_code,
                            ))
                        } else {
                            None
                        };

                        if let Some(ref iid) = item_id
                            && let Some(&idx) = exec_item_step_by_id.get(iid)
                        {
                            if is_err {
                                steps[idx].status = "error".to_string();
                                steps[idx].error_message = err_msg;
                            }
                            if let (Some(start_ms), Some(end_ms)) = (steps[idx].timestamp_ms, ts_ms)
                                && end_ms >= start_ms
                            {
                                steps[idx].latency_ms = (end_ms - start_ms) as f64;
                            }
                        } else {
                            let idx = steps.len();
                            steps.push(PendingStep {
                                step_type: "tool_call",
                                status: if is_err { "error" } else { "ok" }.to_string(),
                                latency_ms: 0.0,
                                timestamp: ts_str.clone(),
                                timestamp_ms: ts_ms,
                                usage: None,
                                tool_name: Some("command_execution".to_string()),
                                tool_args: Some(safe_args),
                                tool_call_id: item_id.clone(),
                                error_message: err_msg,
                            });
                            if let Some(iid) = item_id {
                                exec_item_step_by_id.insert(iid, idx);
                            }
                        }
                    }
                    "mcp_tool_call" => {
                        let tool_name = match (
                            item.get("server").and_then(Value::as_str),
                            item.get("tool").and_then(Value::as_str),
                        ) {
                            (Some(s), Some(t)) if !s.is_empty() && !t.is_empty() => {
                                format!("{s}:{t}")
                            }
                            (_, Some(t)) if !t.is_empty() => t.to_string(),
                            _ => "mcp_tool_call".to_string(),
                        };
                        let raw_args = item.get("arguments").unwrap_or(&Value::Null);
                        let safe_args = sanitize_tool_args(&tool_name, raw_args);
                        let is_err = item.get("error").is_some_and(|e| !e.is_null())
                            || item.get("status").and_then(Value::as_str) == Some("failed");
                        let err_msg = if is_err {
                            let raw_e = item.get("error").and_then(|e| {
                                e.get("message")
                                    .and_then(Value::as_str)
                                    .or_else(|| e.as_str())
                            });
                            Some(sanitize_error_summary(raw_e, None))
                        } else {
                            None
                        };

                        if let Some(ref iid) = item_id
                            && let Some(&idx) = exec_item_step_by_id.get(iid)
                        {
                            if is_err {
                                steps[idx].status = "error".to_string();
                                steps[idx].error_message = err_msg;
                            }
                            if let (Some(start_ms), Some(end_ms)) = (steps[idx].timestamp_ms, ts_ms)
                                && end_ms >= start_ms
                            {
                                steps[idx].latency_ms = (end_ms - start_ms) as f64;
                            }
                        } else {
                            let idx = steps.len();
                            steps.push(PendingStep {
                                step_type: "tool_call",
                                status: if is_err { "error" } else { "ok" }.to_string(),
                                latency_ms: 0.0,
                                timestamp: ts_str.clone(),
                                timestamp_ms: ts_ms,
                                usage: None,
                                tool_name: Some(tool_name),
                                tool_args: Some(safe_args),
                                tool_call_id: item_id.clone(),
                                error_message: err_msg,
                            });
                            if let Some(iid) = item_id {
                                exec_item_step_by_id.insert(iid, idx);
                            }
                        }
                    }
                    "file_change" => {
                        if rec_type == "item.started" {
                            // Wait for item.completed to avoid duplicate file_change steps
                            continue;
                        }
                        let is_err = item.get("status").and_then(Value::as_str) == Some("failed");
                        let changes = item
                            .get("changes")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        if changes.is_empty() {
                            let safe_args = sanitize_tool_args(
                                "apply_file_change",
                                &Value::Object(item.clone()),
                            );
                            steps.push(PendingStep {
                                step_type: "tool_call",
                                status: if is_err { "error" } else { "ok" }.to_string(),
                                latency_ms: 0.0,
                                timestamp: ts_str.clone(),
                                timestamp_ms: ts_ms,
                                usage: None,
                                tool_name: Some("apply_file_change".to_string()),
                                tool_args: Some(safe_args),
                                tool_call_id: item_id.clone(),
                                error_message: if is_err {
                                    Some("file change failed".to_string())
                                } else {
                                    None
                                },
                            });
                        } else {
                            for ch in changes {
                                let raw_path = ch.get("path").and_then(Value::as_str).unwrap_or("");
                                let safe_path = sanitize_path(raw_path);
                                let mut arg_input = Map::new();
                                if !safe_path.is_empty() {
                                    arg_input.insert("path".to_string(), json!(safe_path));
                                }
                                if let Some(kind) = ch.get("kind").and_then(Value::as_str) {
                                    arg_input.insert("kind".to_string(), json!(kind));
                                }
                                let safe_args = sanitize_tool_args(
                                    "apply_file_change",
                                    &Value::Object(arg_input),
                                );
                                steps.push(PendingStep {
                                    step_type: "tool_call",
                                    status: if is_err { "error" } else { "ok" }.to_string(),
                                    latency_ms: 0.0,
                                    timestamp: ts_str.clone(),
                                    timestamp_ms: ts_ms,
                                    usage: None,
                                    tool_name: Some("apply_file_change".to_string()),
                                    tool_args: Some(safe_args),
                                    tool_call_id: item_id.clone(),
                                    error_message: if is_err {
                                        Some("file change failed".to_string())
                                    } else {
                                        None
                                    },
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
            "turn.completed" => {
                if model.is_none()
                    && let Some(m) = obj
                        .get("model")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                {
                    model = Some(m.to_string());
                }
                let usage = obj.get("usage").and_then(UsageTuple::from_value);
                let latency_ms = match (turn_start_ms.or(prev_ts_ms), ts_ms) {
                    (Some(p), Some(c)) if c >= p => (c - p) as f64,
                    _ => 0.0,
                };
                steps.push(PendingStep {
                    step_type: "llm_call",
                    status: "ok".to_string(),
                    latency_ms,
                    timestamp: ts_str.clone(),
                    timestamp_ms: ts_ms,
                    usage,
                    tool_name: None,
                    tool_args: None,
                    tool_call_id: None,
                    error_message: None,
                });
                turn_start_ms = None;
            }
            "turn.failed" => {
                let raw_err = obj.get("error").and_then(|e| {
                    e.get("message")
                        .and_then(Value::as_str)
                        .or_else(|| e.as_str())
                });
                if let Some(e) = obj.get("error") {
                    scan_raw_value(e, &loc, &mut secret_findings, &mut secret_seen);
                }
                steps.push(PendingStep {
                    step_type: "llm_call",
                    status: "error".to_string(),
                    latency_ms: 0.0,
                    timestamp: ts_str.clone(),
                    timestamp_ms: ts_ms,
                    usage: None,
                    tool_name: None,
                    tool_args: None,
                    tool_call_id: None,
                    error_message: Some(sanitize_error_summary(raw_err, None)),
                });
                turn_start_ms = None;
            }
            _ => {}
        }

        if ts_ms.is_some() {
            prev_ts_ms = ts_ms;
        }
    }

    if steps.is_empty() {
        return Err(ImportError::Empty(
            "No Codex LLM turns or tool calls were found in the input log".to_string(),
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
            if s.step_type == "llm_call"
                && let Some(u) = s.usage
            {
                if let Some(inp) = u.input {
                    m.insert("input_tokens".to_string(), json!(inp));
                }
                if let Some(out) = u.output {
                    m.insert("output_tokens".to_string(), json!(out));
                }
                if let Some(cached) = u.clamped_cached() {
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
    trace.insert("provider".to_string(), json!(provider));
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
            "Imported from OpenAI Codex session log (privacy-first: raw prompts, responses, and tool outputs omitted; {} malformed line(s) skipped; {} secret warning(s) redacted).",
            skipped_lines,
            secret_findings.len()
        )),
    );
    trace.insert(
        "import_metadata".to_string(),
        json!({
            "source": "codex",
            "privacy_mode": "strict",
            "records_read": records.len(),
            "skipped_lines": skipped_lines,
            "secret_warnings_count": secret_findings.len(),
        }),
    );
    trace.insert("steps".to_string(), Value::Array(step_values));

    Ok(ImportOutput {
        source: "codex".to_string(),
        trace_json: Value::Object(trace),
        warnings,
        secret_findings,
        skipped_lines,
        records_read: records.len(),
    })
}
