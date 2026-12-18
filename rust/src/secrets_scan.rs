//! Lightweight, deterministic detection of secret-looking strings in traces.
//!
//! The secret value is NEVER returned or printed.

use crate::trace::Trace;
use regex_lite::Regex;
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::sync::LazyLock;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SecretFinding {
    pub pattern: String,
    pub location: String,
    pub redacted: String,
}

static PATTERNS: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    vec![
        (
            "openai_or_anthropic_api_key",
            Regex::new(r"\bsk-(?:ant-|proj-)?[A-Za-z0-9_\-]{16,}").unwrap(),
        ),
        (
            "xai_api_key",
            Regex::new(r"\bxai-[A-Za-z0-9]{16,}").unwrap(),
        ),
        (
            "github_token",
            Regex::new(r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}").unwrap(),
        ),
        (
            "github_fine_grained_pat",
            Regex::new(r"\bgithub_pat_[A-Za-z0-9_]{20,}").unwrap(),
        ),
        (
            "aws_access_key_id",
            Regex::new(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b").unwrap(),
        ),
        (
            "google_api_key",
            Regex::new(r"\bAIza[0-9A-Za-z_\-]{35}\b").unwrap(),
        ),
        (
            "slack_token",
            Regex::new(r"\bxox[abprs]-[A-Za-z0-9\-]{10,}").unwrap(),
        ),
        (
            "private_key_block",
            Regex::new(r"-----BEGIN (?:RSA |EC |OPENSSH |DSA )?PRIVATE KEY-----").unwrap(),
        ),
        (
            "bearer_token",
            Regex::new(r"(?i)\bBearer\s+[A-Za-z0-9._\-]{20,}").unwrap(),
        ),
    ]
});

/// Fast ASCII literal prefilter: returns false immediately if `text` cannot
/// possibly match any of the 9 patterns, avoiding regex overhead on clean steps.
#[inline]
fn might_contain_secret(text: &str) -> bool {
    text.contains("sk-")
        || text.contains("xai-")
        || text.contains("ghp_")
        || text.contains("gho_")
        || text.contains("ghu_")
        || text.contains("ghs_")
        || text.contains("ghr_")
        || text.contains("github_pat_")
        || text.contains("AKIA")
        || text.contains("ASIA")
        || text.contains("AIza")
        || text.contains("xox")
        || text.contains("-----BEGIN ")
        || contains_ascii_case_insensitive(text.as_bytes(), b"bearer")
}

#[inline]
fn contains_ascii_case_insensitive(haystack: &[u8], needle_lower: &[u8]) -> bool {
    if haystack.len() < needle_lower.len() {
        return false;
    }
    haystack
        .windows(needle_lower.len())
        .any(|w| w.eq_ignore_ascii_case(needle_lower))
}

/// Return a safe preview that reveals at most a short prefix.
pub fn redact(matched: &str) -> String {
    let char_count = matched.chars().count();
    let prefix_len = if char_count > 12 { 4 } else { 2 };
    let prefix: String = matched.chars().take(prefix_len).collect();
    format!("{prefix}***[redacted, {char_count} chars]")
}

/// Scan an arbitrary string for secret patterns, appending redacted findings.
pub fn scan_text_into(
    text: &str,
    location: &str,
    out: &mut Vec<SecretFinding>,
    seen: &mut HashSet<(String, &'static str, usize)>,
) {
    if !might_contain_secret(text) {
        return;
    }
    for (name, rx) in PATTERNS.iter() {
        for m in rx.find_iter(text) {
            let key = (location.to_string(), *name, m.start());
            if seen.insert(key) {
                out.push(SecretFinding {
                    pattern: (*name).to_string(),
                    location: location.to_string(),
                    redacted: redact(m.as_str()),
                });
            }
        }
    }
}

/// Find secret-looking strings in a trace. Never includes the secret itself.
pub fn scan_trace(trace: &Trace) -> Vec<SecretFinding> {
    let mut findings = Vec::new();
    let mut seen = HashSet::new();

    let mut top = Map::new();
    if let Some(t) = &trace.task
        && !t.is_empty()
    {
        top.insert("task".to_string(), Value::String(t.clone()));
    }
    if let Some(n) = &trace.notes
        && !n.is_empty()
    {
        top.insert("notes".to_string(), Value::String(n.clone()));
    }
    if !trace.run_id.is_empty() {
        top.insert("run_id".to_string(), Value::String(trace.run_id.clone()));
    }
    let top_json = serde_json::to_string(&Value::Object(top)).unwrap_or_default();
    scan_text_into(&top_json, "trace metadata", &mut findings, &mut seen);

    for s in &trace.steps {
        let raw_json = serde_json::to_string(&s.raw).unwrap_or_default();
        let loc = format!("step {}", s.index);
        scan_text_into(&raw_json, &loc, &mut findings, &mut seen);
    }
    findings
}

pub fn warning_lines(findings: &[SecretFinding]) -> Vec<String> {
    findings
        .iter()
        .map(|f| {
            format!(
                "Possible secret in trace ({}) at {}: {}. Review and redact the trace before sharing it.",
                f.pattern, f.location, f.redacted
            )
        })
        .collect()
}

/// Replace any secret-looking substrings in `text` with their redacted form.
pub fn redact_text(text: &str) -> String {
    if !might_contain_secret(text) {
        return text.to_string();
    }
    let mut out = text.to_string();
    for (_name, rx) in PATTERNS.iter() {
        out = rx
            .replace_all(&out, |caps: &regex_lite::Captures| redact(&caps[0]))
            .into_owned();
    }
    out
}
