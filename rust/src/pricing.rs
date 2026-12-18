//! Transparent, configurable pricing table for cost estimates.
//!
//! Missing pricing is NEVER silently treated as $0.00.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use thiserror::Error;

pub const PRICING_NOTE: &str = "Cost estimates are approximate, based on the built-in pricing table (USD per 1M tokens, see src/agentharness/pricing.py). Override with --pricing.";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct ModelPrice {
    pub input: f64,
    pub output: f64,
}

pub type PricingTable = BTreeMap<String, ModelPrice>;

#[derive(Debug, Error)]
pub enum PricingError {
    #[error("{0}")]
    Invalid(String),
}

pub fn default_pricing() -> PricingTable {
    let mut t = PricingTable::new();
    let entries: &[(&str, f64, f64)] = &[
        // xAI
        ("grok-4", 3.00, 15.00),
        ("grok-4-fast", 0.20, 0.50),
        ("grok-3", 3.00, 15.00),
        ("grok-3-mini", 0.30, 0.50),
        ("grok-code-fast-1", 0.20, 1.50),
        // OpenAI
        ("gpt-5", 1.25, 10.00),
        ("gpt-5-mini", 0.25, 2.00),
        ("gpt-4.1", 2.00, 8.00),
        ("gpt-4.1-mini", 0.40, 1.60),
        ("gpt-4o", 2.50, 10.00),
        ("gpt-4o-mini", 0.15, 0.60),
        // Anthropic
        ("claude-opus-4-1", 15.00, 75.00),
        ("claude-sonnet-4-5", 3.00, 15.00),
        ("claude-haiku-4-5", 1.00, 5.00),
        // Local models have no per-token API charge
        ("ollama/*", 0.0, 0.0),
        ("demo/*", 0.0, 0.0),
    ];
    for &(k, inp, out) in entries {
        t.insert(
            k.to_string(),
            ModelPrice {
                input: inp,
                output: out,
            },
        );
    }
    t
}

pub fn load_pricing(path: Option<&Path>) -> Result<PricingTable, PricingError> {
    let mut table = default_pricing();
    let Some(p) = path else {
        return Ok(table);
    };
    let text = fs::read_to_string(p).map_err(|e| {
        PricingError::Invalid(format!("Could not load pricing file {}: {e}", p.display()))
    })?;
    let data: Value = serde_json::from_str(&text).map_err(|e| {
        PricingError::Invalid(format!("Could not load pricing file {}: {e}", p.display()))
    })?;
    let Some(obj) = data.as_object() else {
        return Err(PricingError::Invalid(format!(
            "Pricing file {} must be a JSON object",
            p.display()
        )));
    };
    for (key, value) in obj {
        let Some(entry) = value.as_object() else {
            return Err(PricingError::Invalid(format!(
                "Pricing entry '{key}' must have 'input' and 'output'"
            )));
        };
        let Some(inp) = entry.get("input").and_then(Value::as_f64) else {
            return Err(PricingError::Invalid(format!(
                "Pricing entry '{key}' must have 'input' and 'output'"
            )));
        };
        let Some(out) = entry.get("output").and_then(Value::as_f64) else {
            return Err(PricingError::Invalid(format!(
                "Pricing entry '{key}' must have 'input' and 'output'"
            )));
        };
        table.insert(
            key.to_lowercase(),
            ModelPrice {
                input: inp,
                output: out,
            },
        );
    }
    Ok(table)
}

/// Return `(Some(price), Some(matched_key))` or `(None, None)` when unknown.
pub fn lookup_price(
    model: &str,
    provider: Option<&str>,
    table: &PricingTable,
) -> (Option<ModelPrice>, Option<String>) {
    let m = model.trim().to_lowercase();
    let prov = provider.unwrap_or("").trim().to_lowercase();

    let mut candidates = Vec::with_capacity(2);
    if !prov.is_empty() {
        candidates.push(format!("{prov}/{m}"));
    }
    candidates.push(m.clone());

    for c in &candidates {
        if let Some(&price) = table.get(c) {
            return (Some(price), Some(c.clone()));
        }
    }

    // Tolerate version suffixes, e.g. claude-sonnet-4-5-20250929
    let mut best: Option<&String> = None;
    let prov_prefix = format!("{prov}/");
    for key in table.keys() {
        let base = key.rsplit('/').next().unwrap_or(key);
        if base.ends_with('*') || (key.contains('/') && !key.starts_with(&prov_prefix)) {
            continue;
        }
        if m.starts_with(base) {
            let is_longer = best.is_none_or(|b| {
                let b_base = b.rsplit('/').next().unwrap_or(b);
                base.len() > b_base.len()
            });
            if is_longer {
                best = Some(key);
            }
        }
    }
    if let Some(b) = best {
        return (table.get(b).copied(), Some(b.clone()));
    }

    if !prov.is_empty() {
        let wild = format!("{prov}/*");
        if let Some(&price) = table.get(&wild) {
            return (Some(price), Some(wild));
        }
    }
    (None, None)
}

pub fn estimate_cost(
    input_tokens: u64,
    output_tokens: u64,
    model: &str,
    provider: Option<&str>,
    table: &PricingTable,
) -> Option<f64> {
    let (price, _) = lookup_price(model, provider, table);
    price.map(|p| {
        (input_tokens as f64) / 1_000_000.0 * p.input
            + (output_tokens as f64) / 1_000_000.0 * p.output
    })
}
