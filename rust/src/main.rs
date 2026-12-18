//! Command-line interface for AgentHarness Inspector (`inspect`, `check`, `advise`, `import`).

use agentharness::advisor::{build_advice, render as render_advice};
use agentharness::checker::{
    CliThresholds, render_text as render_check, resolve_thresholds, run_check,
};
use agentharness::importers::{ImportSource, import_file};
use agentharness::inspect::{
    inspect_trace, render_markdown as render_inspect_md, render_text as render_inspect_text,
};
use agentharness::pricing::load_pricing;
use agentharness::trace::load_trace;
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "agentharness",
    version,
    about = "Find token waste. Prevent expensive agent loops. Fix inefficient AI workflows."
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Analyze an agent trace JSON or JSONL file
    Inspect(InspectArgs),
    /// CI budget gate: fail (exit 1) if a trace exceeds cost/efficiency thresholds
    Check(CheckArgs),
    /// Suggest evidence-backed rules for AGENTS.md, CLAUDE.md or .cursorrules from a trace
    Advise(AdviseArgs),
    /// Import a native Claude Code or OpenAI Codex session log into normalized trace JSON
    Import(ImportArgs),
}

#[derive(Clone, Copy, ValueEnum)]
enum InspectFormat {
    Text,
    Json,
    Markdown,
}

#[derive(Args)]
struct InspectArgs {
    /// Path to a trace JSON or JSONL file
    trace: PathBuf,
    /// Output format
    #[arg(long, value_enum, default_value_t = InspectFormat::Text)]
    format: InspectFormat,
    /// Write the report to this file instead of stdout
    #[arg(short = 'o', long)]
    output: Option<PathBuf>,
    /// JSON file overriding the built-in price table
    #[arg(long)]
    pricing: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
enum CheckFormat {
    Text,
    Json,
}

#[derive(Args)]
struct CheckArgs {
    /// Path to a trace JSON or JSONL file
    trace: PathBuf,
    /// Max estimated cost in USD
    #[arg(long, allow_hyphen_values = true)]
    max_cost: Option<f64>,
    /// Max replay ratio, 0.0-1.0
    #[arg(long, allow_hyphen_values = true)]
    max_replay_ratio: Option<f64>,
    /// Max exact-duplicate tool calls
    #[arg(long, allow_hyphen_values = true)]
    max_duplicate_calls: Option<i64>,
    /// Max total tokens (input + output)
    #[arg(long, allow_hyphen_values = true)]
    max_tokens: Option<i64>,
    /// Max retries after a failed call of the same tool
    #[arg(long, allow_hyphen_values = true)]
    max_retries: Option<i64>,
    /// Max edits to any single file
    #[arg(long, allow_hyphen_values = true)]
    max_file_edits: Option<i64>,
    /// Min prompt-cache hit rate, 0.0-1.0
    #[arg(long, allow_hyphen_values = true)]
    min_cache_hit_rate: Option<f64>,
    /// JSON file of thresholds, e.g. {"max_cost": 0.5}
    #[arg(long)]
    config: Option<PathBuf>,
    /// Print structured JSON (same as --format json)
    #[arg(long)]
    json: bool,
    /// Output format
    #[arg(long, value_enum, default_value_t = CheckFormat::Text)]
    format: CheckFormat,
    /// Write the result to this file instead of stdout
    #[arg(short = 'o', long)]
    output: Option<PathBuf>,
    /// JSON file overriding the built-in price table
    #[arg(long)]
    pricing: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
enum AdviseTarget {
    #[value(name = "agents-md")]
    AgentsMd,
    #[value(name = "claude-md")]
    ClaudeMd,
    #[value(name = "cursorrules")]
    Cursorrules,
    #[value(name = "json")]
    Json,
}

impl AdviseTarget {
    fn as_str(self) -> &'static str {
        match self {
            Self::AgentsMd => "agents-md",
            Self::ClaudeMd => "claude-md",
            Self::Cursorrules => "cursorrules",
            Self::Json => "json",
        }
    }
}

#[derive(Args)]
struct AdviseArgs {
    /// Path to a trace JSON or JSONL file
    trace: PathBuf,
    /// Output style (default: agents-md)
    #[arg(long, value_enum, default_value_t = AdviseTarget::AgentsMd)]
    target: AdviseTarget,
    /// Print structured JSON (same as --target json)
    #[arg(long)]
    json: bool,
    /// Write to this NEW file (refuses to overwrite an existing file)
    #[arg(short = 'o', long)]
    output: Option<PathBuf>,
    /// JSON file overriding the built-in price table
    #[arg(long)]
    pricing: Option<PathBuf>,
}

fn write_or_print(text: &str, output: Option<&Path>) -> Result<(), String> {
    if let Some(out) = output {
        fs::write(out, format!("{text}\n"))
            .map_err(|e| format!("could not write {}: {e}", out.display()))?;
        eprintln!("Wrote {}", out.display());
    } else {
        println!("{text}");
    }
    Ok(())
}

fn run_inspect_cmd(args: InspectArgs) -> i32 {
    let trace = match load_trace(&args.trace) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    let pricing = match load_pricing(args.pricing.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    let result = inspect_trace(&trace, &pricing);
    let text = match args.format {
        InspectFormat::Json => serde_json::to_string_pretty(&result).unwrap_or_default(),
        InspectFormat::Markdown => render_inspect_md(&result),
        InspectFormat::Text => render_inspect_text(&result),
    };
    if let Err(e) = write_or_print(&text, args.output.as_deref()) {
        eprintln!("error: {e}");
        return 2;
    }
    0
}

fn run_check_cmd(args: CheckArgs) -> i32 {
    let trace = match load_trace(&args.trace) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    let pricing = match load_pricing(args.pricing.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    let cli_vals = CliThresholds {
        max_cost: args.max_cost,
        max_replay_ratio: args.max_replay_ratio,
        max_duplicate_calls: args.max_duplicate_calls,
        max_tokens: args.max_tokens,
        max_retries: args.max_retries,
        max_file_edits: args.max_file_edits,
        min_cache_hit_rate: args.min_cache_hit_rate,
    };
    let (thresholds, policy) = match resolve_thresholds(&cli_vals, args.config.as_deref()) {
        Ok(res) => res,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    let res = match run_check(&trace, &thresholds, &policy, &pricing) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    let as_json = args.json || matches!(args.format, CheckFormat::Json);
    let text = if as_json {
        serde_json::to_string_pretty(&res).unwrap_or_default()
    } else {
        render_check(&res)
    };
    if let Err(e) = write_or_print(&text, args.output.as_deref()) {
        eprintln!("error: {e}");
        return 2;
    }
    res.exit_code
}

fn run_advise_cmd(args: AdviseArgs) -> i32 {
    let target = if args.json {
        "json"
    } else {
        args.target.as_str()
    };
    if let Some(out) = &args.output {
        if out.exists() {
            eprintln!(
                "error: refusing to overwrite existing file '{}'. `agentharness advise` never overwrites files; choose a new path, or review the stdout output and merge it yourself.",
                out.display()
            );
            return 2;
        }
        if let Some(parent) = out.parent()
            && !parent.as_os_str().is_empty()
            && !parent.exists()
        {
            eprintln!(
                "error: output directory does not exist: {}",
                parent.display()
            );
            return 2;
        }
    }
    let trace = match load_trace(&args.trace) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    let pricing = match load_pricing(args.pricing.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    let mut advice = build_advice(&trace, &pricing);
    advice.target = Some(target.to_string());
    let text = if target == "json" {
        serde_json::to_string_pretty(&advice).unwrap_or_default()
    } else {
        match render_advice(&advice, target) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("error: {e}");
                return 2;
            }
        }
    };
    if let Err(e) = write_or_print(&text, args.output.as_deref()) {
        eprintln!("error: {e}");
        return 2;
    }
    0
}

#[derive(Clone, Copy, ValueEnum)]
enum CliImportSource {
    /// Automatically detect the session log format
    Auto,
    /// Claude Code session log (JSONL or JSON)
    #[value(name = "claude-code")]
    ClaudeCode,
    /// OpenAI Codex session log (rollout JSONL or codex exec --json)
    Codex,
}

impl From<CliImportSource> for ImportSource {
    fn from(s: CliImportSource) -> Self {
        match s {
            CliImportSource::Auto => ImportSource::Auto,
            CliImportSource::ClaudeCode => ImportSource::ClaudeCode,
            CliImportSource::Codex => ImportSource::Codex,
        }
    }
}

#[derive(Args)]
struct ImportArgs {
    /// Path to a native Claude Code or Codex log file (JSON or JSONL)
    path: PathBuf,
    /// Source agent log format
    #[arg(long, value_enum, default_value_t = CliImportSource::Auto)]
    source: CliImportSource,
    /// Write normalized trace JSON to a new file instead of stdout (never overwrites)
    #[arg(short = 'o', long)]
    output: Option<PathBuf>,
}

fn run_import_cmd(args: ImportArgs) -> i32 {
    if let Some(out) = &args.output {
        if out.exists() {
            eprintln!(
                "error: refusing to overwrite existing file '{}'. `agentharness import` never overwrites files; choose a new path or omit --output to print to stdout.",
                out.display()
            );
            return 2;
        }
        if let Some(parent) = out.parent()
            && !parent.as_os_str().is_empty()
            && !parent.exists()
        {
            eprintln!(
                "error: output directory does not exist: {}",
                parent.display()
            );
            return 2;
        }
    }

    let result = match import_file(&args.path, args.source.into()) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };

    for w in &result.warnings {
        eprintln!("warning: {w}");
    }

    let text = match serde_json::to_string_pretty(&result.trace_json) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: could not serialize normalized trace: {e}");
            return 2;
        }
    };

    if let Err(e) = write_or_print(&text, args.output.as_deref()) {
        eprintln!("error: {e}");
        return 2;
    }
    0
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let code = match cli.command {
        Commands::Inspect(args) => run_inspect_cmd(args),
        Commands::Check(args) => run_check_cmd(args),
        Commands::Advise(args) => run_advise_cmd(args),
        Commands::Import(args) => run_import_cmd(args),
    };
    ExitCode::from(code as u8)
}
