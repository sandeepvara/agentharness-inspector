//! Native log importers for Claude Code and OpenAI Codex sessions.
//!
//! Converts real-world JSON and JSONL session logs into the AgentHarness
//! normalized trace schema (`schema_version: "1.0"`) in privacy-first mode.

pub mod claude_code;
pub mod codex;
pub mod privacy;

use crate::secrets_scan::SecretFinding;
use serde_json::Value;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportSource {
    Auto,
    ClaudeCode,
    Codex,
}

#[derive(Debug, Clone)]
pub struct ParsedRecord {
    pub line_number: usize,
    pub value: Value,
}

#[derive(Debug, Clone)]
pub struct ImportOutput {
    pub source: String,
    pub trace_json: Value,
    pub warnings: Vec<String>,
    pub secret_findings: Vec<SecretFinding>,
    pub skipped_lines: usize,
    pub records_read: usize,
}

#[derive(Debug, Error)]
pub enum ImportError {
    #[error("{0}")]
    Io(String),
    #[error("{0}")]
    UnknownFormat(String),
    #[error("{0}")]
    Empty(String),
    #[error("{0}")]
    Parse(String),
}

/// Read records from a JSONL or JSON log file, gracefully skipping malformed
/// JSONL lines with a safe warning (never echoing raw line contents).
fn read_records(path: &Path) -> Result<(Vec<ParsedRecord>, usize, Vec<String>), ImportError> {
    let path_str = path.to_string_lossy().to_string();
    if !path.exists() {
        return Err(ImportError::Io(format!("Input file not found: {path_str}")));
    }

    let file =
        File::open(path).map_err(|e| ImportError::Io(format!("Could not read {path_str}: {e}")))?;
    let mut reader = BufReader::new(file);

    // Peek at the first non-empty line to decide between JSON array/pretty-JSON vs JSONL
    let mut first_non_empty = String::new();
    let mut first_line_no = 0usize;
    loop {
        first_non_empty.clear();
        let n = reader
            .read_line(&mut first_non_empty)
            .map_err(|e| ImportError::Io(format!("Could not read {path_str}: {e}")))?;
        if n == 0 {
            return Err(ImportError::Empty(format!(
                "Input file is empty: {path_str}"
            )));
        }
        first_line_no += 1;
        if !first_non_empty.trim().is_empty() {
            break;
        }
    }

    let trimmed_first = first_non_empty.trim();

    // Case 1: Whole-file JSON array or pretty-printed JSON object
    if trimmed_first.starts_with('[')
        || (trimmed_first.starts_with('{') && serde_json::from_str::<Value>(trimmed_first).is_err())
    {
        let content = fs::read_to_string(path)
            .map_err(|e| ImportError::Io(format!("Could not read {path_str}: {e}")))?;
        if let Ok(val) = serde_json::from_str::<Value>(&content) {
            return extract_json_records(val, &path_str);
        }
        // If whole-file JSON failed, fall through to line-by-line JSONL recovery
        // (e.g., a JSONL file whose very first line is corrupted!).
    }

    // Case 2: Streaming JSONL with graceful malformed-line recovery
    let file =
        File::open(path).map_err(|e| ImportError::Io(format!("Could not read {path_str}: {e}")))?;
    let reader = BufReader::new(file);
    let mut records = Vec::new();
    let mut skipped_lines = 0usize;
    let mut warnings = Vec::new();

    for (idx, line_res) in reader.lines().enumerate() {
        let line_no = idx + 1;
        let line =
            line_res.map_err(|e| ImportError::Io(format!("Could not read {path_str}: {e}")))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(trimmed) {
            Ok(Value::Object(map)) => {
                records.push(ParsedRecord {
                    line_number: line_no,
                    value: Value::Object(map),
                });
            }
            Ok(_) => {
                skipped_lines += 1;
                warnings.push(format!("Skipped non-object JSON record at line {line_no}"));
            }
            Err(_) => {
                skipped_lines += 1;
                warnings.push(format!("Skipped malformed JSONL record at line {line_no}"));
            }
        }
    }

    if records.is_empty() {
        return Err(ImportError::Parse(format!(
            "No valid JSON objects could be parsed from {path_str} (first non-empty line: {first_line_no}, skipped {skipped_lines} malformed line(s))"
        )));
    }

    Ok((records, skipped_lines, warnings))
}

fn extract_json_records(
    val: Value,
    path_str: &str,
) -> Result<(Vec<ParsedRecord>, usize, Vec<String>), ImportError> {
    match val {
        Value::Array(arr) => {
            let mut records = Vec::with_capacity(arr.len());
            let mut skipped = 0usize;
            let mut warnings = Vec::new();
            for (i, item) in arr.into_iter().enumerate() {
                if item.is_object() {
                    records.push(ParsedRecord {
                        line_number: i + 1,
                        value: item,
                    });
                } else {
                    skipped += 1;
                    warnings.push(format!("Skipped non-object JSON element at index {i}"));
                }
            }
            if records.is_empty() {
                return Err(ImportError::Empty(format!(
                    "JSON array in {path_str} contained no record objects"
                )));
            }
            Ok((records, skipped, warnings))
        }
        Value::Object(map) => {
            // Unwrap common container keys ("events", "messages", "entries", "records", "items")
            for key in ["events", "messages", "entries", "records", "items"] {
                if let Some(Value::Array(arr)) = map.get(key) {
                    let mut records = Vec::with_capacity(arr.len());
                    let mut skipped = 0usize;
                    let mut warnings = Vec::new();
                    for (i, item) in arr.iter().enumerate() {
                        if item.is_object() {
                            records.push(ParsedRecord {
                                line_number: i + 1,
                                value: item.clone(),
                            });
                        } else {
                            skipped += 1;
                            warnings.push(format!(
                                "Skipped non-object element in '{key}' at index {i}"
                            ));
                        }
                    }
                    if !records.is_empty() {
                        return Ok((records, skipped, warnings));
                    }
                }
            }
            // Single record object
            Ok((
                vec![ParsedRecord {
                    line_number: 1,
                    value: Value::Object(map),
                }],
                0,
                Vec::new(),
            ))
        }
        _ => Err(ImportError::Parse(format!(
            "{path_str} must contain a JSON object, JSON array, or JSONL records"
        ))),
    }
}

/// Automatically detect whether parsed records come from Claude Code or Codex.
pub fn detect_source(records: &[ParsedRecord]) -> Option<ImportSource> {
    let mut claude_score = 0usize;
    let mut codex_score = 0usize;

    for rec in records.iter().take(64) {
        let Some(obj) = rec.value.as_object() else {
            continue;
        };
        let rtype = obj.get("type").and_then(Value::as_str).unwrap_or("");

        // Strong Codex rollout signals
        if matches!(
            rtype,
            "session_meta" | "turn_context" | "event_msg" | "response_item" | "compacted"
        ) && obj.get("payload").is_some_and(Value::is_object)
        {
            codex_score += 3;
        }
        // Strong codex exec --json signals
        if matches!(
            rtype,
            "thread.started"
                | "turn.started"
                | "turn.completed"
                | "turn.failed"
                | "item.started"
                | "item.updated"
                | "item.completed"
        ) {
            codex_score += 3;
        }

        // Strong Claude Code signals
        let has_claude_envelope = obj.contains_key("sessionId")
            || obj.contains_key("parentUuid")
            || obj.contains_key("requestId")
            || obj.contains_key("isSidechain");
        if matches!(
            rtype,
            "user" | "assistant" | "system" | "summary" | "progress" | "file-history-snapshot"
        ) {
            if has_claude_envelope {
                claude_score += 3;
            } else if obj.get("message").is_some_and(Value::is_object) {
                claude_score += 2;
            }
        }
        if let Some(msg) = obj.get("message").and_then(Value::as_object) {
            if msg
                .get("usage")
                .and_then(Value::as_object)
                .is_some_and(|u| {
                    u.contains_key("cache_read_input_tokens")
                        || u.contains_key("cache_creation_input_tokens")
                })
            {
                claude_score += 3;
            }
            if msg
                .get("content")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.iter().any(|b| {
                        matches!(
                            b.get("type").and_then(Value::as_str),
                            Some("tool_use" | "tool_result")
                        )
                    })
                })
            {
                claude_score += 2;
            }
        }
        // Standalone message object with Anthropic role + tool_use/tool_result content
        if matches!(
            obj.get("role").and_then(Value::as_str),
            Some("assistant" | "user")
        ) && obj
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter().any(|b| {
                    matches!(
                        b.get("type").and_then(Value::as_str),
                        Some("tool_use" | "tool_result")
                    )
                })
            })
        {
            claude_score += 2;
        }
    }

    if claude_score == 0 && codex_score == 0 {
        return None;
    }
    if claude_score > codex_score {
        Some(ImportSource::ClaudeCode)
    } else if codex_score > claude_score {
        Some(ImportSource::Codex)
    } else {
        None
    }
}

/// Import a Claude Code or Codex log file into the AgentHarness normalized trace schema.
pub fn import_file(path: &Path, source: ImportSource) -> Result<ImportOutput, ImportError> {
    let (records, skipped_lines, warnings) = read_records(path)?;
    let fallback_run_id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("imported-session");

    let resolved = match source {
        ImportSource::Auto => detect_source(&records).ok_or_else(|| {
            ImportError::UnknownFormat(
                "Could not auto-detect log format (supported: claude-code, codex). Pass --source claude-code or --source codex explicitly.".to_string(),
            )
        })?,
        other => other,
    };

    match resolved {
        ImportSource::ClaudeCode => {
            claude_code::import_records(&records, fallback_run_id, skipped_lines, warnings)
        }
        ImportSource::Codex => {
            codex::import_records(&records, fallback_run_id, skipped_lines, warnings)
        }
        ImportSource::Auto => unreachable!(),
    }
}
