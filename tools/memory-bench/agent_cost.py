#!/usr/bin/env python3
"""Token cost per correctly solved task from a local file of graded runs.

The input is JSON: an object with a `runs` array (or that array alone), one row
per arm, task ID and repetition. Each row carries the arm, task id, repetition,
task family, protocol id, model, provider-reported input and output token
counts, a boolean correctness grade, and search and fetch counts:

    {"arm": "memory", "task": "T1", "repetition": 1, "family": "lookup",
     "protocol": "synthetic-example", "model": "synthetic-model",
     "input_tokens": 60, "output_tokens": 40, "correct": true,
     "searches": 1, "fetches": 0}

Raw prompts and answers are not part of the format. All arms must carry the
same protocol and the same trial set (task id and repetition, with one family
per task). Every running attempt counts in the raw totals, wrong completed
runs included; cost per correct answer is all input plus output tokens divided
by correct attempts, and is null when an arm solved nothing. Percentages
against the baseline arm are null when either cost is unavailable or the
baseline cost is zero.

    python3 tools/memory-bench/agent_cost.py INPUT.json [--baseline ARM] [--json OUT.json]
"""

import argparse
import json
import pathlib
import sys

FIELDS = (
    "arm", "task", "repetition", "family", "protocol", "model",
    "input_tokens", "output_tokens", "correct", "searches", "fetches",
)
TEXT_FIELDS = ("arm", "task", "family", "protocol", "model")
COUNT_FIELDS = ("input_tokens", "output_tokens", "searches", "fetches")


class InvalidRuns(ValueError):
    """A graded run file that cannot produce a paired report."""


def _text(value, field, where):
    if not isinstance(value, str) or not value.strip():
        raise InvalidRuns(f"{where}: {field} must be a non-empty string")
    return value


def _count(value, field, where):
    if not isinstance(value, int) or isinstance(value, bool) or value < 0:
        raise InvalidRuns(f"{where}: {field} must be a non-negative whole number")
    return value


def validate_run(raw, index):
    where = f"run {index}"
    if not isinstance(raw, dict):
        raise InvalidRuns(f"{where}: run must be an object")
    for field in FIELDS:
        if field not in raw:
            if field == "correct":
                raise InvalidRuns(f"{where}: missing grade")
            raise InvalidRuns(f"{where}: incomplete run: missing {field}")
    row = {}
    for field in TEXT_FIELDS:
        row[field] = _text(raw[field], field, where)
    repetition = raw["repetition"]
    if not isinstance(repetition, int) or isinstance(repetition, bool) or repetition < 0:
        raise InvalidRuns(f"{where}: repetition must be a non-negative whole number")
    row["repetition"] = repetition
    for field in COUNT_FIELDS:
        row[field] = _count(raw[field], field, where)
    correct = raw["correct"]
    if correct is None:
        raise InvalidRuns(f"{where}: missing grade")
    if not isinstance(correct, bool):
        raise InvalidRuns(f"{where}: correct must be true or false")
    row["correct"] = correct
    return row


def load_runs(path):
    try:
        text = pathlib.Path(path).read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as error:
        raise InvalidRuns(f"cannot read {path}: {error}") from error
    try:
        payload = json.loads(text)
    except json.JSONDecodeError as error:
        raise InvalidRuns(f"{path} is not valid JSON: {error}") from error
    if isinstance(payload, dict):
        if "runs" not in payload:
            raise InvalidRuns(f"{path}: JSON object has no runs array")
        payload = payload["runs"]
    if not isinstance(payload, list) or not payload:
        raise InvalidRuns(f"{path}: expected a non-empty array of runs")
    return payload


def _metrics(rows):
    hits = sum(1 for row in rows if row["correct"])
    input_tokens = sum(row["input_tokens"] for row in rows)
    output_tokens = sum(row["output_tokens"] for row in rows)
    total_tokens = input_tokens + output_tokens
    return {
        "attempts": len(rows),
        "hits": hits,
        "misses": len(rows) - hits,
        "input_tokens": input_tokens,
        "output_tokens": output_tokens,
        "total_tokens": total_tokens,
        "searches": sum(row["searches"] for row in rows),
        "fetches": sum(row["fetches"] for row in rows),
        "cost_per_correct": total_tokens / hits if hits else None,
    }


def _percent(candidate, baseline):
    if candidate is None or baseline is None or baseline == 0:
        return None
    return round((candidate / baseline - 1) * 100, 1)


def _with_baseline(metrics, baseline_metrics, is_baseline):
    compared = dict(metrics)
    base = None if is_baseline or baseline_metrics is None else baseline_metrics["cost_per_correct"]
    compared["cost_per_correct_vs_baseline_pct"] = _percent(metrics["cost_per_correct"], base)
    return compared


def build_report(raw_runs, baseline=None):
    """Validate the paired runs and return the per-arm/family/task report."""
    if not isinstance(raw_runs, list) or not raw_runs:
        raise InvalidRuns("no graded runs were given")
    rows = [validate_run(raw, index) for index, raw in enumerate(raw_runs)]
    arms = []
    by_arm = {}
    task_family = {}
    protocols = set()
    models = set()
    seen = set()
    for row in rows:
        key = (row["arm"], row["task"], row["repetition"])
        if key in seen:
            raise InvalidRuns(
                f"duplicate run for arm {row['arm']!r}, task {row['task']!r}, repetition {row['repetition']}"
            )
        seen.add(key)
        task = row["task"]
        if task in task_family and task_family[task] != row["family"]:
            raise InvalidRuns(
                f"task {task!r} has conflicting families {task_family[task]!r} and {row['family']!r}"
            )
        task_family[task] = row["family"]
        protocols.add(row["protocol"])
        models.add(row["model"])
        if row["arm"] not in by_arm:
            arms.append(row["arm"])
            by_arm[row["arm"]] = {}
        by_arm[row["arm"]][(row["task"], row["repetition"])] = row
    if len(protocols) != 1:
        raise InvalidRuns(f"incompatible protocols across arms: {sorted(protocols)!r}")
    protocol = protocols.pop()
    expected = set(by_arm[arms[0]])
    for arm in arms[1:]:
        have = set(by_arm[arm])
        if have != expected:
            missing = sorted(expected - have)
            extra = sorted(have - expected)
            raise InvalidRuns(
                f"unpaired trials: arm {arm!r} has a different trial set "
                f"(missing {missing[:3]!r}, extra {extra[:3]!r})"
            )
    if baseline is None:
        baseline = arms[0]
    if baseline not in by_arm:
        raise InvalidRuns(f"baseline arm {baseline!r} is not in the runs")
    arm_rows = {
        arm: [by_arm[arm][key] for key in sorted(by_arm[arm])]
        for arm in arms
    }
    arm_overall = {arm: _metrics(arm_rows[arm]) for arm in arms}
    arm_families = {}
    arm_tasks = {}
    for arm in arms:
        families = sorted({row["family"] for row in arm_rows[arm]})
        arm_families[arm] = {
            family: _metrics([row for row in arm_rows[arm] if row["family"] == family])
            for family in families
        }
        tasks = sorted({row["task"] for row in arm_rows[arm]})
        arm_tasks[arm] = {
            task: {
                "family": task_family[task],
                **_metrics([row for row in arm_rows[arm] if row["task"] == task]),
            }
            for task in tasks
        }
    report_arms = {}
    for arm in arms:
        is_baseline = arm == baseline
        report_arms[arm] = {
            "overall": _with_baseline(arm_overall[arm], arm_overall[baseline], is_baseline),
            "families": {
                family: _with_baseline(
                    arm_families[arm][family],
                    arm_families[baseline].get(family),
                    is_baseline,
                )
                for family in arm_families[arm]
            },
            "tasks": {
                task: _with_baseline(
                    arm_tasks[arm][task],
                    arm_tasks[baseline].get(task),
                    is_baseline,
                )
                for task in arm_tasks[arm]
            },
        }
    return {
        "protocol": protocol,
        "models": sorted(models),
        "baseline": baseline,
        "arms": report_arms,
    }


def _cost(value):
    return "unavailable" if value is None else f"{value:,.1f}"


def _percent_text(value):
    return "—" if value is None else f"{value:+.1f}%"


def _metric_columns(metrics):
    return (
        f"{metrics['attempts']:>9}{metrics['hits']:>6}{metrics['input_tokens']:>12,}"
        f"{metrics['output_tokens']:>12,}{metrics['total_tokens']:>12,}"
        f"{metrics['searches']:>9}{metrics['fetches']:>8}"
        f"{_cost(metrics['cost_per_correct']):>14}"
    )


def print_report(report):
    print(
        f"\nAgent token cost per correctly solved task — protocol: {report['protocol']}; "
        f"models: {', '.join(report['models'])}; baseline: {report['baseline']}\n"
    )
    print(
        "Provider-reported input plus output tokens summed over every completed attempt, wrong runs "
        "included, divided by correct attempts; no hook or schema charges are added. — means a "
        "percentage was omitted because an arm's cost is unavailable or the baseline cost is zero."
    )
    print("\nOverall:")
    print(f"  {'arm':<20}{'attempts':>9}{'hits':>6}{'input':>12}{'output':>12}{'total':>12}"
          f"{'searches':>9}{'fetches':>8}{'cost/correct':>14}{'vs baseline':>12}")
    for arm, body in report["arms"].items():
        metrics = body["overall"]
        mark = "baseline" if arm == report["baseline"] else _percent_text(
            metrics["cost_per_correct_vs_baseline_pct"]
        )
        print(f"  {arm:<20}{_metric_columns(metrics)}{mark:>12}")
    print("\nBy task family:")
    print(f"  {'arm':<20}{'family':<18}{'attempts':>9}{'hits':>6}{'input':>12}{'output':>12}"
          f"{'total':>12}{'searches':>9}{'fetches':>8}{'cost/correct':>14}{'vs baseline':>12}")
    for arm, body in report["arms"].items():
        for family, metrics in body["families"].items():
            mark = "baseline" if arm == report["baseline"] else _percent_text(
                metrics["cost_per_correct_vs_baseline_pct"]
            )
            print(f"  {arm:<20}{family:<18}{_metric_columns(metrics)}{mark:>12}")
    print("\nPer task:")
    print(f"  {'arm':<20}{'task':<16}{'family':<16}{'attempts':>9}{'hits':>6}{'input':>12}"
          f"{'output':>12}{'total':>12}{'searches':>9}{'fetches':>8}{'cost/correct':>14}"
          f"{'vs baseline':>12}")
    for arm, body in report["arms"].items():
        for task, metrics in body["tasks"].items():
            mark = "baseline" if arm == report["baseline"] else _percent_text(
                metrics["cost_per_correct_vs_baseline_pct"]
            )
            print(f"  {arm:<20}{task:<16}{metrics['family']:<16}{_metric_columns(metrics)}{mark:>12}")


def run(args):
    try:
        raw_runs = load_runs(args.input)
        report = build_report(raw_runs, baseline=args.baseline)
    except InvalidRuns as error:
        sys.exit(f"agent_cost: {error}")
    print_report(report)
    if args.json:
        pathlib.Path(args.json).write_text(json.dumps(report, indent=2, ensure_ascii=False))
    return report


def parser():
    p = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    p.add_argument("input", help="JSON file of graded runs (object with runs, or a runs array)")
    p.add_argument("--baseline", help="arm whose cost per correct task is the percentage baseline (default: first arm)")
    p.add_argument("--json", help="write the report as JSON to this path")
    return p


def main(argv=None):
    return run(parser().parse_args(argv))


if __name__ == "__main__":
    main()
