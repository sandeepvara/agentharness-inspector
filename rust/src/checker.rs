//! CI budget gate for agent traces (`agentharness check`).

use crate::context_analysis::{is_edit_tool, tool_path};
use crate::format::{fmt_commas, fmt_py_float};
use crate::inspect::{InspectResult, inspect_trace};
use crate::pricing::PricingTable;
use crate::secrets_scan::{SecretFinding, warning_lines};
use crate::trace::Trace;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Clone, Copy)]
pub struct ThresholdSpec {
    pub key: &'static str,
    pub metric: &'static str,
    pub comparison: &'static str,
    pub kind: &'static str,
}

pub const THRESHOLD_SPECS: &[ThresholdSpec] = &[
    ThresholdSpec {
        key: "max_cost",
        metric: "total_cost_usd",
        comparison: "<=",
        kind: "float",
    },
    ThresholdSpec {
        key: "max_replay_ratio",
        metric: "replay_ratio",
        comparison: "<=",
        kind: "ratio",
    },
    ThresholdSpec {
        key: "max_duplicate_calls",
        metric: "duplicate_tool_calls",
        comparison: "<=",
        kind: "int",
    },
    ThresholdSpec {
        key: "max_tokens",
        metric: "total_tokens",
        comparison: "<=",
        kind: "int",
    },
    ThresholdSpec {
        key: "max_retries",
        metric: "retry_loops",
        comparison: "<=",
        kind: "int",
    },
    ThresholdSpec {
        key: "max_file_edits",
        metric: "repeated_file_edits",
        comparison: "<=",
        kind: "int",
    },
    ThresholdSpec {
        key: "min_cache_hit_rate",
        metric: "cache_hit_rate",
        comparison: ">=",
        kind: "ratio",
    },
];

pub const DEFAULT_POLICY: &[(&str, f64)] = &[
    ("max_cost", 1.00),
    ("max_replay_ratio", 0.80),
    ("max_duplicate_calls", 2.0),
    ("max_retries", 3.0),
    ("max_file_edits", 3.0),
];

#[derive(Debug, Error)]
pub enum CheckConfigError {
    #[error("{0}")]
    Invalid(String),
}

fn spec_for(key: &str) -> Option<ThresholdSpec> {
    THRESHOLD_SPECS.iter().copied().find(|s| s.key == key)
}

fn allowed_keys_str() -> String {
    THRESHOLD_SPECS
        .iter()
        .map(|s| s.key)
        .collect::<Vec<_>>()
        .join(", ")
}

fn validate_number(key: &str, value: f64, source: &str) -> Result<f64, CheckConfigError> {
    let Some(spec) = spec_for(key) else {
        return Err(CheckConfigError::Invalid(format!(
            "unknown threshold '{key}' in {source}; allowed: {}",
            allowed_keys_str()
        )));
    };
    if !value.is_finite() {
        return Err(CheckConfigError::Invalid(format!(
            "{key} in {source} must be a finite number"
        )));
    }
    if value < 0.0 {
        return Err(CheckConfigError::Invalid(format!(
            "{key} in {source} must be >= 0, got {value}"
        )));
    }
    if spec.kind == "ratio" && value > 1.0 {
        return Err(CheckConfigError::Invalid(format!(
            "{key} in {source} must be between 0 and 1, got {value}"
        )));
    }
    if spec.kind == "int" && value.fract() != 0.0 {
        return Err(CheckConfigError::Invalid(format!(
            "{key} in {source} must be a whole number, got {value}"
        )));
    }
    Ok(value)
}

fn validate_json_value(key: &str, value: &Value, source: &str) -> Result<f64, CheckConfigError> {
    if spec_for(key).is_none() {
        return Err(CheckConfigError::Invalid(format!(
            "unknown threshold '{key}' in {source}; allowed: {}",
            allowed_keys_str()
        )));
    }
    if value.is_boolean() {
        return Err(CheckConfigError::Invalid(format!(
            "{key} in {source} must be a number, got {value}"
        )));
    }
    let Some(num) = value.as_f64() else {
        return Err(CheckConfigError::Invalid(format!(
            "{key} in {source} must be a number, got {value}"
        )));
    };
    validate_number(key, num, source)
}

pub fn load_config(path: &Path) -> Result<HashMap<String, f64>, CheckConfigError> {
    if !path.exists() {
        return Err(CheckConfigError::Invalid(format!(
            "config file not found: {}",
            path.display()
        )));
    }
    let text = fs::read_to_string(path).map_err(|e| {
        CheckConfigError::Invalid(format!("could not read config {}: {e}", path.display()))
    })?;
    let data: Value = serde_json::from_str(&text).map_err(|e| {
        CheckConfigError::Invalid(format!("could not read config {}: {e}", path.display()))
    })?;
    let Some(mut obj) = data.as_object().cloned() else {
        return Err(CheckConfigError::Invalid(format!(
            "config {} must be a JSON object of threshold names to numbers",
            path.display()
        )));
    };
    if let Some(Value::Object(inner)) = obj.get("thresholds") {
        let mut extra: Vec<&String> = obj.keys().filter(|k| k.as_str() != "thresholds").collect();
        if !extra.is_empty() {
            extra.sort();
            let list = extra
                .into_iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            return Err(CheckConfigError::Invalid(format!(
                "unknown key(s) in config {}: {list}",
                path.display()
            )));
        }
        obj = inner.clone();
    }
    let mut out = HashMap::new();
    let src = format!("config {}", path.display());
    for (k, v) in &obj {
        if v.is_null() {
            continue;
        }
        out.insert(k.clone(), validate_json_value(k, v, &src)?);
    }
    Ok(out)
}

#[derive(Debug, Default, Clone)]
pub struct CliThresholds {
    pub max_cost: Option<f64>,
    pub max_replay_ratio: Option<f64>,
    pub max_duplicate_calls: Option<i64>,
    pub max_tokens: Option<i64>,
    pub max_retries: Option<i64>,
    pub max_file_edits: Option<i64>,
    pub min_cache_hit_rate: Option<f64>,
}

pub fn resolve_thresholds(
    cli: &CliThresholds,
    config_path: Option<&Path>,
) -> Result<(Vec<(String, f64)>, String), CheckConfigError> {
    let mut cli_vals: HashMap<String, f64> = HashMap::new();
    let raw_cli: [(&str, Option<f64>); 7] = [
        ("max_cost", cli.max_cost),
        ("max_replay_ratio", cli.max_replay_ratio),
        (
            "max_duplicate_calls",
            cli.max_duplicate_calls.map(|v| v as f64),
        ),
        ("max_tokens", cli.max_tokens.map(|v| v as f64)),
        ("max_retries", cli.max_retries.map(|v| v as f64)),
        ("max_file_edits", cli.max_file_edits.map(|v| v as f64)),
        ("min_cache_hit_rate", cli.min_cache_hit_rate),
    ];
    for (k, opt) in raw_cli {
        if let Some(v) = opt {
            let flag = format!("--{}", k.replace('_', "-"));
            cli_vals.insert(k.to_string(), validate_number(k, v, &flag)?);
        }
    }

    if cli_vals.is_empty() && config_path.is_none() {
        let defaults = DEFAULT_POLICY
            .iter()
            .map(|&(k, v)| (k.to_string(), v))
            .collect();
        return Ok((defaults, "default".to_string()));
    }

    let mut merged: HashMap<String, f64> = HashMap::new();
    if let Some(cfg) = config_path {
        merged.extend(load_config(cfg)?);
    }
    merged.extend(cli_vals);

    if merged.is_empty() {
        return Err(CheckConfigError::Invalid(format!(
            "config {} sets no thresholds; add at least one of: {}",
            config_path.map_or("<none>".to_string(), |p| p.display().to_string()),
            allowed_keys_str()
        )));
    }

    let ordered = THRESHOLD_SPECS
        .iter()
        .filter_map(|s| merged.get(s.key).map(|&v| (s.key.to_string(), v)))
        .collect();
    Ok((ordered, "configured".to_string()))
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckItem {
    pub threshold_key: String,
    pub metric: String,
    pub actual: Value,
    pub threshold: Value,
    pub comparison: String,
    pub passed: bool,
    pub status: String,
    pub explanation: String,
    pub evidence: Vec<String>,
    pub evidence_data: Vec<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckSummary {
    pub evaluated: usize,
    pub passed: usize,
    pub failed: usize,
    pub failed_metrics: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckResult {
    pub passed: bool,
    pub trace: String,
    pub run_id: String,
    pub model: String,
    pub synthetic: bool,
    pub policy: String,
    pub thresholds: Map<String, Value>,
    pub pricing_status: String,
    pub checks: Vec<CheckItem>,
    pub summary: CheckSummary,
    pub sensitive_findings: Vec<SecretFinding>,
    pub warnings: Vec<String>,
    pub exit_code: i32,
}

fn fmt_metric_val(metric: &str, v: Option<f64>) -> String {
    let Some(val) = v else {
        return "unknown".to_string();
    };
    if metric == "total_cost_usd" {
        return format!("${val:.4}");
    }
    if matches!(metric, "replay_ratio" | "cache_hit_rate") {
        return format!("{val:.4}");
    }
    if val.fract() == 0.0 && val >= 0.0 {
        return fmt_commas(val as u64);
    }
    format!("{val}")
}

fn fmt_policy_num(key: &str, v: f64) -> String {
    let is_int_kind = spec_for(key).is_some_and(|s| s.kind == "int");
    if is_int_kind {
        return format!("{}", v as u64);
    }
    format!("{v:.2}")
}

fn threshold_json_val(spec: ThresholdSpec, v: f64) -> Value {
    if spec.kind == "int" {
        Value::from(v as u64)
    } else {
        Value::from(v)
    }
}

fn steps_join(ix: &[i64]) -> String {
    ix.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn build_evidence(
    key: &str,
    r: &InspectResult,
    edits: &BTreeMap<String, Vec<i64>>,
) -> (Vec<String>, Vec<Value>) {
    let ca = &r.context_analysis;
    let mut ev = Vec::new();
    let mut data = Vec::new();

    match key {
        "max_cost" => {
            if let Some(p) = r.cost.price_per_1m {
                ev.push(format!(
                    "{} input + {} output tokens at ${}/1M in, ${}/1M out (price key '{}')",
                    fmt_commas(r.tokens.input),
                    fmt_commas(r.tokens.output),
                    fmt_py_float(p.input),
                    fmt_py_float(p.output),
                    r.cost.pricing_key.as_deref().unwrap_or("")
                ));
            }
            data.push(json!({
                "input_tokens": r.tokens.input,
                "output_tokens": r.tokens.output,
                "pricing_key": r.cost.pricing_key,
            }));
        }
        "max_replay_ratio" => {
            let rp = &ca.replay;
            ev.push(format!(
                "{} of {} LLM input tokens were replayed context; {} compaction event(s), longest run without a context drop: {} LLM calls",
                fmt_commas(rp.replayed_input_tokens),
                fmt_commas(ca.total_llm_input_tokens),
                ca.compaction.compaction_events,
                rp.longest_monotonic_run_llm_calls
            ));
            for s in ca.spikes.top.iter().take(2) {
                if s.downstream_replay_cost > 0 {
                    let tools = if s.attributed_tool_calls.is_empty() {
                        "no tool call".to_string()
                    } else {
                        s.attributed_tool_calls
                            .iter()
                            .map(|t| {
                                format!(
                                    "{} (step {})",
                                    t.tool_name.as_deref().unwrap_or(""),
                                    t.step_index
                                )
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                    };
                    ev.push(format!(
                        "jump +{} tokens between steps {} and {} after {tools}: up to {} downstream replayed tokens",
                        fmt_commas(s.jump_tokens),
                        s.from_step_index,
                        s.to_step_index,
                        fmt_commas(s.downstream_replay_cost)
                    ));
                    if let Ok(v) = serde_json::to_value(s) {
                        data.push(v);
                    }
                }
            }
        }
        "max_duplicate_calls" => {
            for d in &r.repeated_tool_calls.details {
                if d.category == "exact_duplicate" {
                    ev.push(format!(
                        "step {}: {} repeated identical arguments from step {} with no other tool call in between",
                        d.step_index, d.tool_name, d.previous_step_index
                    ));
                    if let Ok(v) = serde_json::to_value(d) {
                        data.push(v);
                    }
                }
            }
        }
        "max_tokens" => {
            ev.push(format!(
                "{} input + {} output tokens across {} LLM calls",
                fmt_commas(r.tokens.input),
                fmt_commas(r.tokens.output),
                r.steps.llm_calls
            ));
            if let Some(peak_idx) = ca.peak_step_index {
                ev.push(format!(
                    "largest prompt: {} input tokens at step {peak_idx}",
                    fmt_commas(ca.peak_input_tokens)
                ));
            }
        }
        "max_retries" => {
            let errs: HashMap<i64, Option<&str>> = r
                .tool_failures
                .errors
                .iter()
                .map(|e| (e.step_index, e.error_message.as_deref()))
                .collect();
            for d in &r.repeated_tool_calls.details {
                if d.category == "retry_after_error" {
                    let msg = errs
                        .get(&d.previous_step_index)
                        .and_then(|&m| m)
                        .map(|m| format!(" ({m})"))
                        .unwrap_or_default();
                    ev.push(format!(
                        "step {}: {} retried after step {} failed{msg}",
                        d.step_index, d.tool_name, d.previous_step_index
                    ));
                    if let Ok(v) = serde_json::to_value(d) {
                        data.push(v);
                    }
                }
            }
        }
        "max_file_edits" => {
            let mut sorted: Vec<(&String, &Vec<i64>)> = edits.iter().collect();
            sorted.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(b.0)));
            for (path, ix) in sorted.into_iter().take(3) {
                ev.push(format!(
                    "'{path}' edited {} time(s) at steps {}",
                    ix.len(),
                    steps_join(ix)
                ));
                data.push(json!({
                    "path": path,
                    "edits": ix.len(),
                    "step_indices": ix,
                }));
            }
        }
        "min_cache_hit_rate" => {
            let c = &ca.cache;
            if c.reported {
                ev.push(format!(
                    "{} of {} input tokens cached on {} of {} LLM calls reporting cache",
                    fmt_commas(c.cached_input_tokens.unwrap_or(0)),
                    fmt_commas(c.input_tokens_on_reporting_calls.unwrap_or(0)),
                    c.llm_calls_reporting_cache,
                    c.llm_calls
                ));
                if let Ok(v) = serde_json::to_value(c) {
                    data.push(v);
                }
            }
        }
        _ => {}
    }

    (ev, data)
}

pub fn run_check(
    trace: &Trace,
    thresholds: &[(String, f64)],
    policy: &str,
    pricing: &PricingTable,
) -> Result<CheckResult, CheckConfigError> {
    if thresholds.is_empty() {
        return Err(CheckConfigError::Invalid(
            "no thresholds to evaluate".to_string(),
        ));
    }

    let r = inspect_trace(trace, pricing);
    let ca = &r.context_analysis;

    let mut edits: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    for s in &trace.steps {
        if s.step_type == "tool_call"
            && is_edit_tool(s.tool_name.as_deref())
            && let Some(path) = tool_path(&s.tool_args)
        {
            edits.entry(path).or_default().push(s.index);
        }
    }
    let max_file_edits = edits.values().map(Vec::len).max().unwrap_or(0) as u64;

    let dups = *r
        .repeated_tool_calls
        .by_category
        .get("exact_duplicate")
        .unwrap_or(&0) as u64;
    let retries = *r
        .repeated_tool_calls
        .by_category
        .get("retry_after_error")
        .unwrap_or(&0) as u64;

    let mut checks = Vec::with_capacity(thresholds.len());
    let mut thresholds_map = Map::new();

    for (key, limit) in thresholds {
        let spec = spec_for(key)
            .ok_or_else(|| CheckConfigError::Invalid(format!("unknown threshold '{key}'")))?;
        thresholds_map.insert(key.clone(), threshold_json_val(spec, *limit));

        let (actual_f64, actual_json): (Option<f64>, Value) = match spec.metric {
            "total_cost_usd" => (
                r.cost.estimated_usd,
                r.cost.estimated_usd.map_or(Value::Null, Value::from),
            ),
            "replay_ratio" => (
                Some(ca.replay.replay_ratio),
                Value::from(ca.replay.replay_ratio),
            ),
            "duplicate_tool_calls" => (Some(dups as f64), Value::from(dups)),
            "total_tokens" => (Some(r.tokens.total as f64), Value::from(r.tokens.total)),
            "retry_loops" => (Some(retries as f64), Value::from(retries)),
            "repeated_file_edits" => (Some(max_file_edits as f64), Value::from(max_file_edits)),
            "cache_hit_rate" => (
                ca.cache.cache_hit_rate,
                ca.cache.cache_hit_rate.map_or(Value::Null, Value::from),
            ),
            _ => (None, Value::Null),
        };

        let (ev, data) = build_evidence(key, &r, &edits);

        let (passed, status, explanation) = if spec.metric == "total_cost_usd"
            && actual_f64.is_none()
        {
            (
                false,
                "cost_unknown".to_string(),
                format!(
                    "Cost could not be verified: no price is known for model '{}' (provider '{}') and the trace records no cost, so --max-cost {} cannot be checked. Unknown cost is NOT treated as $0.00. Add the model to a pricing JSON file and pass --pricing to evaluate this budget.",
                    r.model,
                    r.provider,
                    fmt_metric_val(spec.metric, Some(*limit))
                ),
            )
        } else if spec.metric == "cache_hit_rate" && actual_f64.is_none() {
            (
                false,
                "cache_not_reported".to_string(),
                "Cache hit rate could not be verified: no llm_call step reports 'cached_input_tokens'. Missing cache telemetry is not treated as a pass."
                    .to_string(),
            )
        } else if spec.metric == "replay_ratio" && ca.llm_calls < 2 {
            (
                true,
                "not_applicable".to_string(),
                "Fewer than 2 LLM calls, so there is no replayed context to measure.".to_string(),
            )
        } else {
            let act = actual_f64.unwrap_or(0.0);
            let ok = if spec.comparison == "<=" {
                act <= *limit
            } else {
                act >= *limit
            };
            let a_str = fmt_metric_val(spec.metric, actual_f64);
            let l_str = fmt_metric_val(spec.metric, Some(*limit));
            let expl = if ok {
                format!(
                    "{} {a_str} is within the limit ({} {l_str}).",
                    spec.metric, spec.comparison
                )
            } else {
                format!(
                    "{} {a_str} violates the limit ({} {l_str}).",
                    spec.metric, spec.comparison
                )
            };
            (ok, if ok { "pass" } else { "fail" }.to_string(), expl)
        };

        let kept_ev = if !passed || key == "max_cost" {
            ev
        } else {
            ev.into_iter().take(1).collect()
        };

        checks.push(CheckItem {
            threshold_key: key.clone(),
            metric: spec.metric.to_string(),
            actual: actual_json,
            threshold: threshold_json_val(spec, *limit),
            comparison: spec.comparison.to_string(),
            passed,
            status,
            explanation,
            evidence: kept_ev,
            evidence_data: data,
        });
    }

    let failed_metrics: Vec<String> = checks
        .iter()
        .filter(|c| !c.passed)
        .map(|c| c.metric.clone())
        .collect();
    let all_passed = failed_metrics.is_empty();
    let evaluated = checks.len();
    let failed_count = failed_metrics.len();

    let findings = r.sensitive_findings;
    let mut warnings = trace.warnings.clone();
    warnings.extend(warning_lines(&findings));

    Ok(CheckResult {
        passed: all_passed,
        trace: trace.path.clone(),
        run_id: trace.run_id.clone(),
        model: trace.model.clone(),
        synthetic: trace.synthetic,
        policy: policy.to_string(),
        thresholds: thresholds_map,
        pricing_status: if r.cost.estimated_usd.is_some() {
            "known".to_string()
        } else {
            "unknown".to_string()
        },
        checks,
        summary: CheckSummary {
            evaluated,
            passed: evaluated - failed_count,
            failed: failed_count,
            failed_metrics,
        },
        sensitive_findings: findings,
        warnings,
        exit_code: if all_passed { 0 } else { 1 },
    })
}

pub fn render_text(res: &CheckResult) -> String {
    let mut lines = vec![
        "AgentHarness check - CI budget gate".to_string(),
        "=".repeat(40),
    ];
    if res.synthetic {
        lines.push("NOTE: this is a SYNTHETIC sample trace, not a real agent run.".to_string());
    }
    lines.push(format!("File:    {}", res.trace));
    lines.push(format!("Model:   {}", res.model));

    let thresh_list = THRESHOLD_SPECS
        .iter()
        .filter_map(|s| {
            res.thresholds
                .get(s.key)
                .and_then(Value::as_f64)
                .map(|v| format!("{}={}", s.key, fmt_policy_num(s.key, v)))
        })
        .collect::<Vec<_>>()
        .join(", ");

    if res.policy == "default" {
        lines.push(format!(
            "Policy:  [default policy] no threshold flags or --config given, so the built-in defaults are evaluated: {thresh_list}"
        ));
    } else {
        lines.push(format!(
            "Policy:  [configured] only the thresholds given by flags/--config are evaluated: {thresh_list}"
        ));
    }
    if res.pricing_status == "unknown" {
        lines.push(
            "Pricing: UNKNOWN - no price for this model; cost is not $0.00, it is unverified."
                .to_string(),
        );
    }
    lines.push(String::new());

    let mut rows: Vec<[String; 4]> = vec![[
        "Metric".to_string(),
        "Actual".to_string(),
        "Limit".to_string(),
        "Result".to_string(),
    ]];
    for c in &res.checks {
        let actual_str = fmt_metric_val(&c.metric, c.actual.as_f64());
        let limit_str = format!(
            "{} {}",
            c.comparison,
            fmt_metric_val(&c.metric, c.threshold.as_f64())
        );
        let res_str = if c.passed {
            "PASS".to_string()
        } else if c.status != "fail" {
            format!("FAIL ({})", c.status)
        } else {
            "FAIL".to_string()
        };
        rows.push([c.metric.clone(), actual_str, limit_str, res_str]);
    }
    let mut widths = [0usize; 4];
    for row in &rows {
        for j in 0..4 {
            widths[j] = widths[j].max(row[j].len());
        }
    }
    for (i, row) in rows.iter().enumerate() {
        let formatted = format!(
            "  {:<w0$}  {:<w1$}  {:<w2$}  {:<w3$}",
            row[0],
            row[1],
            row[2],
            row[3],
            w0 = widths[0],
            w1 = widths[1],
            w2 = widths[2],
            w3 = widths[3],
        );
        lines.push(formatted.trim_end().to_string());
        if i == 0 {
            lines.push(format!(
                "  {}  {}  {}  {}",
                "-".repeat(widths[0]),
                "-".repeat(widths[1]),
                "-".repeat(widths[2]),
                "-".repeat(widths[3]),
            ));
        }
    }

    let failed: Vec<&CheckItem> = res.checks.iter().filter(|c| !c.passed).collect();
    if !failed.is_empty() {
        lines.push(String::new());
        lines.push("Failures".to_string());
        for c in failed {
            lines.push(format!("  FAIL {}: {}", c.metric, c.explanation));
            for e in &c.evidence {
                lines.push(format!("       - {e}"));
            }
        }
    }
    if !res.warnings.is_empty() {
        lines.push(String::new());
        lines.push("Warnings".to_string());
        for w in &res.warnings {
            lines.push(format!("  - {w}"));
        }
    }
    lines.push(String::new());
    let s = &res.summary;
    let failed_suffix = if s.failed_metrics.is_empty() {
        String::new()
    } else {
        format!("; failed: {}", s.failed_metrics.join(", "))
    };
    lines.push(format!(
        "Result: {} ({}/{} checks passed{failed_suffix}) - exit code {}",
        if res.passed { "PASS" } else { "FAIL" },
        s.passed,
        s.evaluated,
        res.exit_code
    ));
    lines.join("\n")
}
