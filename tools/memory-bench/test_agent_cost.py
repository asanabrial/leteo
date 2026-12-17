"""Self-checks for agent_cost.py: paired graded runs, costs and the text report."""

import contextlib
import io
import json
import pathlib
import tempfile
import unittest

import agent_cost as ac

HERE = pathlib.Path(__file__).resolve().parent


def run(arm="memory", task="T1", repetition=1, family="lookup", protocol="proto", model="model",
        input_tokens=10, output_tokens=0, correct=True, searches=0, fetches=0, **extra):
    row = {
        "arm": arm, "task": task, "repetition": repetition, "family": family,
        "protocol": protocol, "model": model, "input_tokens": input_tokens,
        "output_tokens": output_tokens, "correct": correct,
        "searches": searches, "fetches": fetches,
    }
    row.update(extra)
    return row


class Costs(unittest.TestCase):
    def test_wrong_runs_count_toward_cost(self):
        rows = [
            run(task="T1", repetition=1, input_tokens=60, output_tokens=40, correct=True, searches=1),
            run(task="T1", repetition=2, input_tokens=30, output_tokens=20, correct=False,
                searches=2, fetches=1),
            run(task="T2", family="debug", repetition=1, input_tokens=100, output_tokens=50,
                correct=True, searches=3, fetches=2),
        ]
        report = ac.build_report(rows)
        metrics = report["arms"]["memory"]["overall"]
        self.assertEqual((metrics["attempts"], metrics["hits"], metrics["misses"]), (3, 2, 1))
        self.assertEqual((metrics["input_tokens"], metrics["output_tokens"], metrics["total_tokens"]),
                         (190, 110, 300))
        self.assertEqual((metrics["searches"], metrics["fetches"]), (6, 3))
        self.assertEqual(metrics["cost_per_correct"], 150.0)

    def test_zero_correct_arm_has_null_ratio_with_raw_totals_preserved(self):
        rows = [
            run(arm="memory", task="T1", input_tokens=60, output_tokens=40, correct=True),
            run(arm="none", task="T1", input_tokens=25, output_tokens=15, correct=False,
                searches=2, fetches=1),
        ]
        report = ac.build_report(rows)
        empty = report["arms"]["none"]["overall"]
        self.assertIsNone(empty["cost_per_correct"])
        self.assertEqual((empty["attempts"], empty["hits"], empty["misses"]), (1, 0, 1))
        self.assertEqual((empty["input_tokens"], empty["output_tokens"], empty["total_tokens"]),
                         (25, 15, 40))
        self.assertEqual((empty["searches"], empty["fetches"]), (2, 1))
        self.assertIsNone(empty["cost_per_correct_vs_baseline_pct"])
        self.assertEqual(report["arms"]["memory"]["overall"]["cost_per_correct"], 100.0)

    def test_zero_correct_baseline_leaves_other_arms_without_percentage(self):
        rows = [
            run(arm="memory", task="T1", input_tokens=30, output_tokens=20, correct=False),
            run(arm="none", task="T1", input_tokens=100, output_tokens=100, correct=True),
        ]
        report = ac.build_report(rows, baseline="memory")
        self.assertIsNone(report["arms"]["memory"]["overall"]["cost_per_correct"])
        self.assertEqual(report["arms"]["none"]["overall"]["cost_per_correct"], 200.0)
        self.assertIsNone(report["arms"]["none"]["overall"]["cost_per_correct_vs_baseline_pct"])
        self.assertIsNone(report["arms"]["none"]["families"]["lookup"]["cost_per_correct_vs_baseline_pct"])
        self.assertIsNone(report["arms"]["none"]["tasks"]["T1"]["cost_per_correct_vs_baseline_pct"])

    def test_zero_baseline_cost_omits_percentage_comparison(self):
        rows = [
            run(arm="baseline", task="T1", input_tokens=0, output_tokens=0, correct=True),
            run(arm="other", task="T1", input_tokens=40, output_tokens=10, correct=True),
        ]
        report = ac.build_report(rows)
        self.assertEqual(report["arms"]["baseline"]["overall"]["cost_per_correct"], 0.0)
        self.assertEqual(report["arms"]["other"]["overall"]["cost_per_correct"], 50.0)
        self.assertIsNone(report["arms"]["other"]["overall"]["cost_per_correct_vs_baseline_pct"])
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            ac.print_report(report)
        self.assertIn("unavailable or the baseline cost is zero", buf.getvalue())

    def test_percentage_uses_the_selected_baseline(self):
        rows = [
            run(arm="memory", task="T1", input_tokens=50, output_tokens=50, correct=True),
            run(arm="none", task="T1", input_tokens=100, output_tokens=100, correct=True),
        ]
        report = ac.build_report(rows, baseline="none")
        self.assertEqual(report["arms"]["memory"]["overall"]["cost_per_correct_vs_baseline_pct"], -50.0)
        self.assertIsNone(report["arms"]["none"]["overall"]["cost_per_correct_vs_baseline_pct"])
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            ac.print_report(report)
        self.assertIn("-50.0%", buf.getvalue())

    def test_overall_totals_come_from_runs_not_a_mean_of_family_ratios(self):
        rows = [
            run(task="T1", family="A", input_tokens=60, output_tokens=40, correct=True),
            run(task="T2", family="A", input_tokens=40, output_tokens=60, correct=True),
            run(task="T3", family="B", input_tokens=250, output_tokens=150, correct=True),
        ]
        arm = ac.build_report(rows)["arms"]["memory"]
        self.assertEqual((arm["overall"]["attempts"], arm["overall"]["hits"]), (3, 3))
        self.assertEqual(arm["overall"]["total_tokens"], 600)
        self.assertEqual(arm["overall"]["cost_per_correct"], 200.0)
        self.assertEqual(arm["families"]["A"]["cost_per_correct"], 100.0)
        self.assertEqual(arm["families"]["B"]["cost_per_correct"], 400.0)
        self.assertNotEqual(arm["overall"]["cost_per_correct"], (100.0 + 400.0) / 2)
        self.assertEqual(arm["tasks"]["T1"]["family"], "A")
        self.assertEqual(arm["tasks"]["T3"]["total_tokens"], 400)


class Rejections(unittest.TestCase):
    def invalid(self, rows, pattern):
        with self.assertRaisesRegex(ac.InvalidRuns, pattern):
            ac.build_report(rows)

    def test_rejects_unpaired_trials_incompatible_protocols_invalid_counts_and_missing_grades(self):
        with self.subTest("unpaired trials"):
            self.invalid([run(arm="a", task="T1"), run(arm="b", task="T2")], "unpaired trials")
        with self.subTest("duplicate run key"):
            row = run(arm="a", task="T1")
            self.invalid([row, dict(row)], "duplicate run")
        with self.subTest("incompatible protocols"):
            self.invalid([run(arm="a", task="T1", protocol="p1"),
                          run(arm="b", task="T1", protocol="p2")], "incompatible protocols")
        with self.subTest("conflicting family"):
            self.invalid([run(arm="a", task="T1", family="f1"),
                          run(arm="b", task="T1", family="f2")], "conflicting families")
        for field, value in (("input_tokens", -1), ("output_tokens", 1.5),
                             ("searches", True), ("fetches", "2")):
            with self.subTest(invalid_count=field):
                bad = run(arm="a", task="T1")
                bad[field] = value
                self.invalid([bad, run(arm="b", task="T1")], field)
        with self.subTest("missing count field"):
            bad = run(arm="a", task="T1")
            del bad["input_tokens"]
            self.invalid([bad, run(arm="b", task="T1")], "incomplete run")
        with self.subTest("missing grade key"):
            bad = run(arm="a", task="T1")
            del bad["correct"]
            self.invalid([bad, run(arm="b", task="T1")], "missing grade")
        with self.subTest("null grade"):
            self.invalid([run(arm="a", task="T1", correct=None),
                          run(arm="b", task="T1")], "missing grade")
        with self.subTest("non-boolean grade"):
            self.invalid([run(arm="a", task="T1", correct="yes"),
                          run(arm="b", task="T1")], "true or false")
        with self.subTest("unknown baseline"):
            with self.assertRaisesRegex(ac.InvalidRuns, "baseline arm"):
                ac.build_report([run(arm="a", task="T1")], baseline="missing")


class CommandLine(unittest.TestCase):
    def test_reads_local_file_prints_summary_and_writes_json_without_raw_content(self):
        rows = [
            run(arm="memory", task="T1", protocol="proto", model="model",
                input_tokens=60, output_tokens=40, correct=True,
                prompt="SECRET-PROMPT", answer="SECRET-ANSWER"),
            run(arm="none", task="T1", protocol="proto", model="model",
                input_tokens=20, output_tokens=10, correct=False),
        ]
        d = pathlib.Path(tempfile.mkdtemp())
        source, out = d / "runs.json", d / "report.json"
        source.write_text(json.dumps({"runs": rows}))
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            report = ac.main([str(source), "--json", str(out)])
        text = buf.getvalue()
        self.assertEqual(report["baseline"], "memory")
        self.assertIn("Agent token cost per correctly solved task", text)
        self.assertIn("protocol: proto", text)
        self.assertIn("baseline: memory", text)
        self.assertIn("T1", text)
        self.assertIn("100.0", text)
        self.assertIn("unavailable", text)
        saved = json.loads(out.read_text())
        self.assertEqual(saved["arms"]["memory"]["overall"]["cost_per_correct"], 100.0)
        self.assertIsNone(saved["arms"]["none"]["overall"]["cost_per_correct"])
        for secret in ("SECRET-PROMPT", "SECRET-ANSWER"):
            self.assertNotIn(secret, text)
            self.assertNotIn(secret, out.read_text())

    def test_committed_example_is_the_synthetic_report_in_the_docs(self):
        report = ac.build_report(ac.load_runs(HERE / "agent_cost_data" / "example.json"))
        self.assertEqual(report["protocol"], "synthetic-example")
        self.assertEqual(report["models"], ["synthetic-model"])
        memory = report["arms"]["with-memory"]["overall"]
        self.assertEqual((memory["attempts"], memory["hits"], memory["total_tokens"], memory["cost_per_correct"]),
                         (3, 2, 300, 150.0))
        none = report["arms"]["without-memory"]["overall"]
        self.assertEqual((none["attempts"], none["hits"], none["total_tokens"]), (3, 0, 180))
        self.assertIsNone(none["cost_per_correct"])

    def test_accepts_a_bare_runs_array_and_refuses_bad_files(self):
        d = pathlib.Path(tempfile.mkdtemp())
        good = d / "good.json"
        good.write_text(json.dumps([run(arm="a", task="T1")]))
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            report = ac.main([str(good)])
        self.assertEqual(report["protocol"], "proto")
        missing = d / "missing.json"
        missing.write_text(json.dumps({"other": []}))
        with self.assertRaisesRegex(ac.InvalidRuns, "no runs array"):
            ac.load_runs(missing)
        bad = d / "bad.json"
        bad.write_text(json.dumps({"runs": None}))
        with self.assertRaisesRegex(ac.InvalidRuns, "non-empty array"):
            ac.load_runs(bad)
        broken = d / "broken.json"
        broken.write_text("{not json")
        with self.assertRaisesRegex(ac.InvalidRuns, "not valid JSON"):
            ac.load_runs(broken)


if __name__ == "__main__":
    unittest.main()
