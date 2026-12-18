"""Command-line interface: agentharness inspect | benchmark | compare."""

from __future__ import annotations

import argparse
import sys
from pathlib import Path
from typing import Sequence

from agentharness import __version__
from agentharness.benchmarks.tasks import TASK_IDS, get_tasks
from agentharness.inspect import inspect_trace
from agentharness.pricing import load_pricing
from agentharness.providers.base import ProviderError, get_provider
from agentharness.report import compare_render, inspect_markdown, inspect_text, to_json
from agentharness.runner import build_report, run_suite
from agentharness.trace import TraceError, load_trace


def _write_or_print(text: str, output: str | None) -> None:
    if output:
        Path(output).write_text(text + "\n", encoding="utf-8")
        print(f"Wrote {output}", file=sys.stderr)
    else:
        print(text)


def cmd_inspect(args: argparse.Namespace) -> int:
    try:
        trace = load_trace(args.trace)
        pricing = load_pricing(args.pricing)
    except (TraceError, ValueError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2
    result = inspect_trace(trace, pricing)
    if args.format == "json":
        text = to_json(result)
    elif args.format == "markdown":
        text = inspect_markdown(result)
    else:
        text = inspect_text(result)
    _write_or_print(text, args.output)
    return 0


def _run_models(specs: list[str], args: argparse.Namespace) -> tuple[dict | None, int]:
    try:
        tasks = get_tasks(args.tasks)
        pricing = load_pricing(args.pricing)
        providers = [get_provider(s, demo=args.demo) for s in specs]
    except (ValueError, ProviderError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return None, 2

    # Check keys up front so we fail before doing any work.
    import os

    for p in providers:
        if p.requires_key and p.key_env and not os.environ.get(p.key_env, "").strip():
            print(
                f"error: {p.name} needs an API key, but {p.key_env} is not set. "
                f"Set it (export {p.key_env}=...) or run offline with --demo, e.g. --model demo:{p.name}.",
                file=sys.stderr,
            )
            return None, 2

    runs = []
    progress = (lambda m: print(m, file=sys.stderr)) if args.verbose else None
    for p in providers:
        runs.append(run_suite(p, tasks, pricing, keep_responses=not args.no_responses, progress=progress))
    report = build_report(runs, tasks, demo=args.demo)
    if any(run["summary"]["errors"] for run in runs):
        return report, 1
    return report, 0


def cmd_benchmark(args: argparse.Namespace) -> int:
    report, code = _run_models([args.model], args)
    if report is None:
        return code
    _write_or_print(compare_render(report, args.format), args.output)
    if code == 1:
        for run in report["runs"]:
            for r in run["results"]:
                if "error" in r:
                    print(f"error: {r['task_id']}: {r['error']}", file=sys.stderr)
    return code


def cmd_compare(args: argparse.Namespace) -> int:
    specs = [s.strip() for s in args.models.split(",") if s.strip()]
    if len(specs) < 1:
        print("error: --models needs at least one provider:model entry", file=sys.stderr)
        return 2
    report, code = _run_models(specs, args)
    if report is None:
        return code
    _write_or_print(compare_render(report, args.format), args.output)
    return code


def _add_bench_options(p: argparse.ArgumentParser) -> None:
    p.add_argument("--tasks", default="all", help="all or a comma-separated list of task ids: " + ", ".join(TASK_IDS))
    p.add_argument("--demo", action="store_true", help="use the offline simulated demo provider (no API keys, no network)")
    p.add_argument("--format", choices=["table", "json", "markdown"], default="table")
    p.add_argument("--output", "-o", help="write the report to this file instead of stdout")
    p.add_argument("--pricing", help="JSON file overriding the built-in price table")
    p.add_argument("--no-responses", action="store_true", help="omit model responses from JSON output")
    p.add_argument("--verbose", "-v", action="store_true", help="print progress to stderr")


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="agentharness",
        description="Inspect AI coding-agent traces and benchmark models on reproducible coding tasks.",
    )
    parser.add_argument("--version", action="version", version=f"agentharness {__version__}")
    sub = parser.add_subparsers(dest="command", required=True)

    pi = sub.add_parser("inspect", help="analyze an agent trace JSON file")
    pi.add_argument("trace", help="path to a trace JSON file (see docs/trace-format.md)")
    pi.add_argument("--format", choices=["text", "json", "markdown"], default="text")
    pi.add_argument("--output", "-o", help="write the report to this file instead of stdout")
    pi.add_argument("--pricing", help="JSON file overriding the built-in price table")
    pi.set_defaults(func=cmd_inspect)

    pb = sub.add_parser("benchmark", help="run the coding benchmark suite on one model")
    pb.add_argument("--model", required=True, help="provider:model, e.g. grok:grok-4, openai:gpt-4o-mini, anthropic:claude-sonnet-4-5, ollama:llama3, demo:grok")
    _add_bench_options(pb)
    pb.set_defaults(func=cmd_benchmark)

    pc = sub.add_parser("compare", help="run the benchmark suite on several models side by side")
    pc.add_argument("--models", required=True, help="comma-separated provider:model list, e.g. demo:grok,demo:openai,demo:claude")
    _add_bench_options(pc)
    pc.set_defaults(func=cmd_compare)

    pl = sub.add_parser("tasks", help="list benchmark tasks")
    pl.set_defaults(func=lambda a: (print("\n".join(f"{t.id}: {t.title} - {t.evaluation}" for t in get_tasks())), 0)[1])
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return args.func(args)
    except BrokenPipeError:  # pragma: no cover
        return 0
    except KeyboardInterrupt:  # pragma: no cover
        print("interrupted", file=sys.stderr)
        return 130


if __name__ == "__main__":  # pragma: no cover
    raise SystemExit(main())
