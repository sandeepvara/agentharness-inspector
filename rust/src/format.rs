//! Formatting and numeric helpers matching the Python v0.3.0 reference output.

/// Format an unsigned integer with thousands separators (e.g., `12345` -> `"12,345"`).
pub fn fmt_commas(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// Format an `f64` rounded to 0 decimal places with thousands separators (like Python `f"{v:,.0f}"`).
pub fn fmt_commas_f64_0(v: f64) -> String {
    let rounded = round_half_even(v);
    if rounded < 0.0 {
        format!("-{}", fmt_commas((-rounded) as u64))
    } else {
        fmt_commas(rounded as u64)
    }
}

/// Round-half-to-even to match Python's built-in `round()`.
pub fn round_half_even(x: f64) -> f64 {
    x.round_ties_even()
}

/// Round `x` to `digits` decimal places using round-half-to-even.
pub fn round_n(x: f64, digits: i32) -> f64 {
    let factor = 10_f64.powi(digits);
    let r = (x * factor).round_ties_even() / factor;
    if r == 0.0 { 0.0 } else { r }
}

pub fn ratio_4(a: f64, b: f64) -> f64 {
    if b == 0.0 { 0.0 } else { round_n(a / b, 4) }
}

pub fn fmt_ms(ms: Option<f64>) -> String {
    match ms {
        None => "-".to_string(),
        Some(v) if v >= 1000.0 => format!("{:.2} s", v / 1000.0),
        Some(v) => format!("{:.0} ms", v),
    }
}

pub fn fmt_cost(c: Option<f64>) -> String {
    match c {
        None => "unknown".to_string(),
        Some(v) => format!("${v:.4}"),
    }
}

pub fn fmt_pct_1(x: Option<f64>) -> String {
    match x {
        None => "-".to_string(),
        Some(v) => format!("{:.1}%", v * 100.0),
    }
}

pub fn fmt_pct_0(x: f64) -> String {
    format!("{:.0}%", x * 100.0)
}

/// Format an `f64` the way Python's `str(float)` does (e.g. `3.0` -> `"3.0"`, `0.25` -> `"0.25"`).
pub fn fmt_py_float(v: f64) -> String {
    let s = format!("{v}");
    if !s.contains('.') && !s.contains('e') && !s.contains('E') && v.is_finite() {
        format!("{s}.0")
    } else {
        s
    }
}
