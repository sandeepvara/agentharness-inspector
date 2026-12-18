//! Privacy-first sanitization and secret scanning for native log importers.
//!
//! Native agent session logs frequently contain source code, credentials, file
//! paths, prompts, and proprietary outputs. This module scans raw values for
//! secrets BEFORE stripping them, and extracts only the minimal diagnostic
//! metadata required by `inspect`, `check`, and `advise`.

use crate::secrets_scan::{SecretFinding, redact_text, scan_text_into};
use crate::trace::canonical_args;
use serde_json::{Map, Value};
use std::collections::HashSet;

const PATH_KEYS: &[&str] = &[
    "file_path",
    "path",
    "filepath",
    "file",
    "filename",
    "target_file",
    "notebook_path",
];

const SHELL_TOOL_HINTS: &[&str] = &[
    "bash",
    "shell",
    "exec_command",
    "command_execution",
    "terminal",
    "run_command",
    "sh",
];

const MAX_ERROR_SUMMARY_CHARS: usize = 120;

/// Deterministic 64-bit FNV-1a hash formatted as 12 lowercase hex characters.
///
/// Used to fingerprint canonical raw tool arguments so identical calls are
/// detected as exact duplicates / retries without storing raw argument values.
pub fn fnv1a_fingerprint(input: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("h:{:012x}", hash & 0x0000_ffff_ffff_ffff)
}

/// Recursively scan all string values in a raw JSON value for secrets.
///
/// Only redacted findings are recorded; raw secrets are never stored.
pub fn scan_raw_value(
    value: &Value,
    location: &str,
    findings: &mut Vec<SecretFinding>,
    seen: &mut HashSet<(String, &'static str, usize)>,
) {
    match value {
        Value::String(s) => {
            if !s.is_empty() {
                scan_text_into(s, location, findings, seen);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                scan_raw_value(item, location, findings, seen);
            }
        }
        Value::Object(map) => {
            for v in map.values() {
                scan_raw_value(v, location, findings, seen);
            }
        }
        _ => {}
    }
}

/// Strip OS user home directory prefixes so local usernames are not leaked,
/// while preserving relative project paths for edit-thrash and file analysis.
pub fn sanitize_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    // Unix: /Users/<user>/... or /home/<user>/...
    for prefix in ["/Users/", "/home/"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            if let Some(slash) = rest.find('/') {
                return format!("~{}", &rest[slash..]);
            }
            return "~".to_string();
        }
    }
    // Windows: C:\Users\<user>\... or C:/Users/<user>/...
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 10
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        let after_drive = &trimmed[3..];
        let lower = after_drive.to_ascii_lowercase();
        if lower.starts_with("users\\") || lower.starts_with("users/") {
            let after_users = &after_drive[6..];
            if let Some(pos) = after_users.find(['\\', '/']) {
                let tail = after_users[pos..].replace('\\', "/");
                return format!("~{tail}");
            }
            return "~".to_string();
        }
    }
    redact_text(trimmed)
}

/// Extract ONLY the base executable name from a shell command string, stripping
/// leading environment variable assignments (e.g. `TOKEN=abc pytest -q` -> `pytest`).
/// Never returns arguments, flags, URLs, or inline secret values.
pub fn extract_shell_executable(command: &str) -> Option<String> {
    let first_segment = command
        .split([';', '|', '&', '\n'])
        .map(str::trim)
        .find(|s| !s.is_empty())?;

    for token in first_segment.split_whitespace() {
        // Skip leading env assignments like FOO=bar
        if token.contains('=') && !token.starts_with('-') && !token.starts_with('/') {
            continue;
        }
        // Strip surrounding quotes and directory path (e.g. /usr/bin/pytest -> pytest)
        let unquoted = token.trim_matches(|c| c == '"' || c == '\'');
        let base = unquoted
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(unquoted)
            .trim();
        if !base.is_empty() && base.len() <= 64 {
            return Some(redact_text(base));
        }
    }
    None
}

fn is_shell_tool(tool_name: &str) -> bool {
    let lower = tool_name.to_ascii_lowercase();
    SHELL_TOOL_HINTS
        .iter()
        .any(|h| lower == *h || lower.contains(h))
}

/// Produce privacy-safe minimal `tool_args` containing ONLY diagnostic metadata:
/// - sanitized `path` (if a file path argument was present)
/// - base `command` executable name (for shell tools, never arguments/env values)
/// - safe numeric line bounds (`offset`, `limit`) when present
/// - deterministic `args_hash` of the canonical raw arguments for duplicate/retry detection
///
/// Raw file contents, diffs, prompts, queries, and inline shell arguments are omitted.
pub fn sanitize_tool_args(tool_name: &str, raw_args: &Value) -> Value {
    let canonical = canonical_args(raw_args);
    let mut out = Map::new();
    out.insert(
        "args_hash".to_string(),
        Value::String(fnv1a_fingerprint(&canonical)),
    );

    if let Some(map) = raw_args.as_object() {
        // File path metadata (used by context_analysis::tool_path & edit_thrash)
        for &k in PATH_KEYS {
            if let Some(s) = map.get(k).and_then(Value::as_str) {
                let clean = sanitize_path(s);
                if !clean.is_empty() {
                    out.insert("path".to_string(), Value::String(clean));
                    break;
                }
            }
        }

        // Safe numeric line-range bounds for file reads
        for &k in &["offset", "limit", "start_line", "end_line"] {
            if let Some(n) = map.get(k).and_then(Value::as_u64) {
                out.insert(k.to_string(), Value::Number(n.into()));
            }
        }

        // Shell executable name only (never raw command string or flags)
        if is_shell_tool(tool_name) {
            let cmd_str = map
                .get("command")
                .or_else(|| map.get("cmd"))
                .and_then(|v| match v {
                    Value::String(s) => Some(s.as_str()),
                    Value::Array(arr) => arr.first().and_then(Value::as_str),
                    _ => None,
                });
            if let Some(cmd) = cmd_str
                && let Some(exe) = extract_shell_executable(cmd)
            {
                out.insert("command".to_string(), Value::String(exe));
            }
        }
    } else if let Some(s) = raw_args.as_str() {
        if is_shell_tool(tool_name)
            && let Some(exe) = extract_shell_executable(s)
        {
            out.insert("command".to_string(), Value::String(exe));
        } else if let Some(path) = extract_patch_path(s) {
            // apply_patch raw patch text: extract only the target path, never the diff
            out.insert("path".to_string(), Value::String(sanitize_path(&path)));
        }
    }

    Value::Object(out)
}

/// Extract the first target file path from an `apply_patch` diff header without
/// retaining any diff content.
pub fn extract_patch_path(patch: &str) -> Option<String> {
    for line in patch.lines() {
        let trimmed = line.trim();
        for prefix in [
            "*** Update File: ",
            "*** Add File: ",
            "*** Delete File: ",
            "+++ b/",
            "--- a/",
        ] {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                let p = rest.trim();
                if !p.is_empty() && p != "/dev/null" {
                    return Some(p.to_string());
                }
            }
        }
    }
    None
}

/// Build a short, privacy-safe error summary without dumping raw file contents
/// or unredacted secrets.
pub fn sanitize_error_summary(raw_error: Option<&str>, exit_code: Option<i64>) -> String {
    if let Some(code) = exit_code
        && code != 0
    {
        return format!("command exited with status {code}");
    }
    let Some(raw) = raw_error else {
        return "tool execution failed".to_string();
    };
    let first_line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    if first_line.is_empty() {
        return "tool execution failed".to_string();
    }
    let redacted = redact_text(first_line);
    if redacted.chars().count() > MAX_ERROR_SUMMARY_CHARS {
        let truncated: String = redacted.chars().take(MAX_ERROR_SUMMARY_CHARS).collect();
        format!("{truncated}...")
    } else {
        redacted
    }
}
