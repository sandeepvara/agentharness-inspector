//! Loading and validation for the AgentHarness normalized trace format.
//!
//! Supports both standard single-object JSON traces and streaming line-delimited
//! JSONL traces (`.jsonl` / `.ndjson` or multi-line JSON objects).

use serde_json::{Map, Value};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use thiserror::Error;

pub const SCHEMA_VERSION: &str = "1.0";
pub const STEP_TYPES: &[&str] = &["llm_call", "tool_call"];
pub const STATUSES: &[&str] = &["ok", "error"];

#[derive(Debug, Error)]
pub enum TraceError {
    #[error("{0}")]
    Invalid(String),
}

#[derive(Debug, Clone)]
pub struct Step {
    pub index: i64,
    pub step_type: String,
    pub latency_ms: f64,
    pub status: String,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub tool_name: Option<String>,
    pub tool_args: Value,
    pub error_message: Option<String>,
    pub cached_input_tokens: Option<u64>,
    pub raw: Value,
}

#[derive(Debug, Clone)]
pub struct Trace {
    pub path: String,
    pub schema_version: String,
    pub run_id: String,
    pub model: String,
    pub provider: String,
    pub steps: Vec<Step>,
    pub started_at_ms: Option<i64>,
    pub ended_at_ms: Option<i64>,
    pub task: Option<String>,
    pub synthetic: bool,
    pub notes: Option<String>,
    pub warnings: Vec<String>,
}

/// Parse an ISO-8601 timestamp into UTC epoch milliseconds.
///
/// Accepts formats supported by Python `datetime.fromisoformat` with optional
/// fractional seconds and `Z` / `+HH:MM` / `-HH:MM` timezone offsets.
pub fn parse_iso8601_ms(value: Option<&Value>, label: &str) -> Result<Option<i64>, TraceError> {
    let Some(v) = value else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    let Some(raw) = v.as_str() else {
        return Err(TraceError::Invalid(format!(
            "'{label}' must be an ISO-8601 string"
        )));
    };
    let s = raw.trim();
    parse_iso8601_str(s).map(Some).ok_or_else(|| {
        TraceError::Invalid(format!(
            "'{label}' is not a valid ISO-8601 timestamp: '{raw}'"
        ))
    })
}

fn parse_iso8601_str(s: &str) -> Option<i64> {
    // Split date and time on 'T', 't', or ' '
    let sep_pos = s.find(['T', 't', ' '])?;
    let date_part = &s[..sep_pos];
    let rest = &s[sep_pos + 1..];

    let mut dp = date_part.split('-');
    let year: i64 = dp.next()?.parse().ok()?;
    let month: u32 = dp.next()?.parse().ok()?;
    let day: u32 = dp.next()?.parse().ok()?;
    if dp.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let max_day = days_in_month(year, month);
    if day > max_day {
        return None;
    }

    // Extract timezone suffix
    let (time_part, tz_offset_secs): (&str, i64) = if let Some(t) = rest.strip_suffix(['Z', 'z']) {
        (t, 0)
    } else if let Some(pos) = rest.rfind(['+', '-']) {
        let tz = &rest[pos..];
        let sign: i64 = if tz.starts_with('-') { -1 } else { 1 };
        let tz_body = &tz[1..];
        let (h_str, m_str) = if let Some(colon) = tz_body.find(':') {
            (&tz_body[..colon], &tz_body[colon + 1..])
        } else if tz_body.len() == 4 {
            (&tz_body[..2], &tz_body[2..])
        } else {
            return None;
        };
        let th: i64 = h_str.parse().ok()?;
        let tm: i64 = m_str.parse().ok()?;
        if !(0..=23).contains(&th) || !(0..=59).contains(&tm) {
            return None;
        }
        (&rest[..pos], sign * (th * 3600 + tm * 60))
    } else {
        (rest, 0)
    };

    // Parse HH:MM:SS[.frac]
    let (hms, frac_ms): (&str, i64) = if let Some(dot) = time_part.find('.') {
        let frac = &time_part[dot + 1..];
        if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        // Take first 3 digits (milliseconds), padding with zeros if shorter
        let mut ms_str = String::with_capacity(3);
        for (i, ch) in frac.chars().enumerate() {
            if i < 3 {
                ms_str.push(ch);
            }
        }
        while ms_str.len() < 3 {
            ms_str.push('0');
        }
        let ms: i64 = ms_str.parse().ok()?;
        (&time_part[..dot], ms)
    } else {
        (time_part, 0)
    };

    let mut tp = hms.split(':');
    let hour: i64 = tp.next()?.parse().ok()?;
    let min: i64 = tp.next()?.parse().ok()?;
    let sec: i64 = tp.next().unwrap_or("0").parse().ok()?;
    if tp.next().is_some()
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=59).contains(&sec)
    {
        return None;
    }

    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + hour * 3600 + min * 60 + sec - tz_offset_secs;
    Some(secs * 1000 + frac_ms)
}

fn is_leap_year(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0)
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(y) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn int_or_none(value: Option<&Value>, label: &str) -> Result<Option<u64>, TraceError> {
    let Some(v) = value else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    if v.is_boolean() {
        return Err(TraceError::Invalid(format!(
            "'{label}' must be a non-negative number"
        )));
    }
    if let Some(u) = v.as_u64() {
        return Ok(Some(u));
    }
    if let Some(i) = v.as_i64() {
        if i < 0 {
            return Err(TraceError::Invalid(format!(
                "'{label}' must be a non-negative number"
            )));
        }
        return Ok(Some(i as u64));
    }
    if let Some(f) = v.as_f64() {
        if f < 0.0 || !f.is_finite() {
            return Err(TraceError::Invalid(format!(
                "'{label}' must be a non-negative number"
            )));
        }
        return Ok(Some(f as u64));
    }
    Err(TraceError::Invalid(format!(
        "'{label}' must be a non-negative number"
    )))
}

fn value_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn parse_step(raw_val: Value, i: usize, warnings: &mut Vec<String>) -> Result<Step, TraceError> {
    let Some(raw) = raw_val.as_object() else {
        return Err(TraceError::Invalid(format!("steps[{i}] must be an object")));
    };

    let stype = raw.get("type").and_then(Value::as_str).unwrap_or("");
    if !STEP_TYPES.contains(&stype) {
        return Err(TraceError::Invalid(format!(
            "steps[{i}].type must be one of ('llm_call', 'tool_call'), got {:?}",
            raw.get("type")
        )));
    }

    let status = match raw.get("status") {
        None => "ok",
        Some(v) => v.as_str().unwrap_or(""),
    };
    if !STATUSES.contains(&status) {
        return Err(TraceError::Invalid(format!(
            "steps[{i}].status must be one of ('ok', 'error'), got {:?}",
            raw.get("status")
        )));
    }

    let latency_ms = match raw.get("latency_ms") {
        None | Some(Value::Null) => 0.0,
        Some(v) if v.is_boolean() => {
            return Err(TraceError::Invalid(format!(
                "steps[{i}].latency_ms must be a non-negative number"
            )));
        }
        Some(v) => match v.as_f64() {
            Some(f) if f >= 0.0 && f.is_finite() => f,
            _ => {
                return Err(TraceError::Invalid(format!(
                    "steps[{i}].latency_ms must be a non-negative number"
                )));
            }
        },
    };

    let tool_name = match raw.get("tool_name") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let s = value_to_string(v);
            if s.is_empty() { None } else { Some(s) }
        }
    };
    if stype == "tool_call" && tool_name.is_none() {
        return Err(TraceError::Invalid(format!(
            "steps[{i}] is a tool_call but has no 'tool_name'"
        )));
    }

    let input_tokens = int_or_none(raw.get("input_tokens"), &format!("steps[{i}].input_tokens"))?;
    let output_tokens = int_or_none(
        raw.get("output_tokens"),
        &format!("steps[{i}].output_tokens"),
    )?;

    if stype == "llm_call"
        && raw.get("input_tokens").is_none_or(Value::is_null)
        && raw.get("output_tokens").is_none_or(Value::is_null)
    {
        warnings.push(format!(
            "steps[{i}] (llm_call) has no token counts; counted as 0"
        ));
    }

    let mut cached = int_or_none(
        raw.get("cached_input_tokens"),
        &format!("steps[{i}].cached_input_tokens"),
    )?;
    if let Some(c) = cached {
        if stype != "llm_call" {
            warnings.push(format!(
                "steps[{i}] is a {stype}; 'cached_input_tokens' is ignored"
            ));
            cached = None;
        } else {
            let inp = input_tokens.unwrap_or(0);
            if c > inp {
                return Err(TraceError::Invalid(format!(
                    "steps[{i}].cached_input_tokens ({c}) cannot be greater than input_tokens ({inp})"
                )));
            }
        }
    }

    let index = match raw.get("index") {
        Some(Value::Number(n)) => n.as_i64().unwrap_or(i as i64),
        _ => i as i64,
    };

    let tool_args = raw.get("tool_args").cloned().unwrap_or(Value::Null);
    let error_message = raw.get("error_message").and_then(|v| {
        if v.is_null() {
            None
        } else {
            Some(value_to_string(v))
        }
    });

    Ok(Step {
        index,
        step_type: stype.to_string(),
        latency_ms,
        status: status.to_string(),
        input_tokens,
        output_tokens,
        tool_name,
        tool_args,
        error_message,
        cached_input_tokens: cached,
        raw: raw_val,
    })
}

pub fn parse_trace(data: Value, path: &str) -> Result<Trace, TraceError> {
    let Some(obj) = data.as_object() else {
        return Err(TraceError::Invalid(
            "Trace must be a JSON object".to_string(),
        ));
    };
    for key in ["run_id", "model", "steps"] {
        if !obj.contains_key(key) {
            return Err(TraceError::Invalid(format!(
                "Missing required field '{key}'"
            )));
        }
    }
    let Some(raw_steps) = obj.get("steps").and_then(Value::as_array) else {
        return Err(TraceError::Invalid("'steps' must be a list".to_string()));
    };

    let mut warnings = Vec::new();
    let version = match obj.get("schema_version") {
        None => {
            warnings.push(format!(
                "No 'schema_version' field; assuming {SCHEMA_VERSION}"
            ));
            SCHEMA_VERSION.to_string()
        }
        Some(v) => {
            let ver = value_to_string(v);
            if ver.split('.').next() != SCHEMA_VERSION.split('.').next() {
                warnings.push(format!(
                    "Trace schema_version {ver} is newer than supported {SCHEMA_VERSION}"
                ));
            }
            ver
        }
    };

    let mut steps = Vec::with_capacity(raw_steps.len());
    for (i, raw_step) in raw_steps.iter().cloned().enumerate() {
        steps.push(parse_step(raw_step, i, &mut warnings)?);
    }

    build_trace_from_meta(obj, path, version, steps, warnings)
}

fn build_trace_from_meta(
    obj: &Map<String, Value>,
    path: &str,
    version: String,
    steps: Vec<Step>,
    warnings: Vec<String>,
) -> Result<Trace, TraceError> {
    let run_id = obj
        .get("run_id")
        .map(value_to_string)
        .ok_or_else(|| TraceError::Invalid("Missing required field 'run_id'".to_string()))?;
    let model = obj
        .get("model")
        .map(value_to_string)
        .ok_or_else(|| TraceError::Invalid("Missing required field 'model'".to_string()))?;
    let provider = obj
        .get("provider")
        .filter(|v| !v.is_null())
        .map(value_to_string)
        .unwrap_or_else(|| "unknown".to_string());
    let task = obj
        .get("task")
        .filter(|v| !v.is_null())
        .map(value_to_string);
    let notes = obj
        .get("notes")
        .filter(|v| !v.is_null())
        .map(value_to_string);
    let synthetic = obj
        .get("synthetic")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let started_at_ms = parse_iso8601_ms(obj.get("started_at"), "started_at")?;
    let ended_at_ms = parse_iso8601_ms(obj.get("ended_at"), "ended_at")?;

    Ok(Trace {
        path: path.to_string(),
        schema_version: version,
        run_id,
        model,
        provider,
        steps,
        started_at_ms,
        ended_at_ms,
        task,
        synthetic,
        notes,
        warnings,
    })
}

/// Stream a JSONL trace file line-by-line using `BufReader::lines()`.
///
/// Supports:
/// - Line 1 as a metadata object (`{"run_id": "...", "model": "...", ...}`) followed by step lines.
/// - Single-line standard JSON trace containing `"steps": [...]`.
/// - Pure step lines where metadata is omitted (defaults `run_id` to filename stem and `model` to `"unknown"`).
pub fn load_trace_jsonl(path: &Path) -> Result<Trace, TraceError> {
    let path_str = path.to_string_lossy().to_string();
    let file = File::open(path)
        .map_err(|e| TraceError::Invalid(format!("Could not read {path_str}: {e}")))?;
    let reader = BufReader::new(file);

    let mut meta: Option<Map<String, Value>> = None;
    let mut steps: Vec<Step> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut saw_any = false;

    for (line_no, line_res) in reader.lines().enumerate() {
        let line =
            line_res.map_err(|e| TraceError::Invalid(format!("Could not read {path_str}: {e}")))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        saw_any = true;
        let val: Value = serde_json::from_str(trimmed).map_err(|e| {
            TraceError::Invalid(format!(
                "{path_str} line {} is not valid JSON: {e}",
                line_no + 1
            ))
        })?;
        let Some(obj) = val.as_object() else {
            return Err(TraceError::Invalid(format!(
                "{path_str} line {} must be a JSON object",
                line_no + 1
            )));
        };

        // If the first non-empty line is a full standard trace object with "steps", parse directly.
        if meta.is_none() && steps.is_empty() && obj.contains_key("steps") {
            return parse_trace(val, &path_str);
        }

        let is_step = obj
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|t| STEP_TYPES.contains(&t));

        if meta.is_none() && !is_step {
            meta = Some(obj.clone());
        } else {
            let step_idx = steps.len();
            steps.push(parse_step(val, step_idx, &mut warnings)?);
        }
    }

    if !saw_any {
        return Err(TraceError::Invalid(format!(
            "{path_str} is empty; expected JSON or JSONL trace"
        )));
    }

    let obj = meta.ok_or_else(|| {
        TraceError::Invalid(
            "JSONL trace is missing a metadata header line with 'run_id' and 'model'".to_string(),
        )
    })?;

    for key in ["run_id", "model"] {
        if !obj.contains_key(key) {
            return Err(TraceError::Invalid(format!(
                "Missing required field '{key}'"
            )));
        }
    }

    let version = match obj.get("schema_version") {
        None => {
            warnings.push(format!(
                "No 'schema_version' field; assuming {SCHEMA_VERSION}"
            ));
            SCHEMA_VERSION.to_string()
        }
        Some(v) => {
            let ver = value_to_string(v);
            if ver.split('.').next() != SCHEMA_VERSION.split('.').next() {
                warnings.push(format!(
                    "Trace schema_version {ver} is newer than supported {SCHEMA_VERSION}"
                ));
            }
            ver
        }
    };

    build_trace_from_meta(&obj, &path_str, version, steps, warnings)
}

/// Load a trace from disk. Uses streaming JSONL for `.jsonl` / `.ndjson` files
/// (or when a file contains multiple newline-delimited JSON objects), and
/// buffered streaming JSON parsing for standard `.json` trace files.
pub fn load_trace(path: &Path) -> Result<Trace, TraceError> {
    let path_str = path.to_string_lossy().to_string();
    if !path.exists() {
        return Err(TraceError::Invalid(format!(
            "Trace file not found: {path_str}"
        )));
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    if matches!(ext.as_deref(), Some("jsonl" | "ndjson")) {
        return load_trace_jsonl(path);
    }

    // Peek at the first non-empty line to detect JSONL even without a .jsonl extension.
    {
        let file = File::open(path)
            .map_err(|e| TraceError::Invalid(format!("Could not read {path_str}: {e}")))?;
        let mut reader = BufReader::new(file);
        let mut first_line = String::new();
        loop {
            first_line.clear();
            let n = reader
                .read_line(&mut first_line)
                .map_err(|e| TraceError::Invalid(format!("Could not read {path_str}: {e}")))?;
            if n == 0 {
                break;
            }
            if !first_line.trim().is_empty() {
                break;
            }
        }
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(first_line.trim())
            && !map.contains_key("steps")
        {
            // Check if there is another non-empty line following
            let mut next_line = String::new();
            while reader
                .read_line(&mut next_line)
                .map_err(|e| TraceError::Invalid(format!("Could not read {path_str}: {e}")))?
                > 0
            {
                if !next_line.trim().is_empty() {
                    return load_trace_jsonl(path);
                }
                next_line.clear();
            }
        }
    }

    let file = File::open(path)
        .map_err(|e| TraceError::Invalid(format!("Could not read {path_str}: {e}")))?;
    let reader = BufReader::new(file);
    let data: Value = serde_json::from_reader(reader)
        .map_err(|e| TraceError::Invalid(format!("{path_str} is not valid JSON: {e}")))?;
    parse_trace(data, &path_str)
}

/// Stable compact JSON string form of tool arguments, with object keys sorted.
pub fn canonical_args(args: &Value) -> String {
    let sorted = sort_json_keys(args);
    serde_json::to_string(&sorted).unwrap_or_else(|_| format!("{args:?}"))
}

fn sort_json_keys(v: &Value) -> Value {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for k in keys {
                out.insert(k.clone(), sort_json_keys(&map[k]));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(sort_json_keys).collect()),
        other => other.clone(),
    }
}
