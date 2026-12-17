"""Self-checks for session_cost.py: what it counts, how it scores, and that it stays off the stores it is given.

    python3 -m unittest discover -s tools/memory-bench -p 'test_*.py'

No real engine is started. The end-to-end case drives the labels mode with a
stub binary that answers the prompt hook from a fixed rule, which exercises the
copy, the isolated environment, the time cut and the scoring together.
"""
import contextlib
import hashlib
import io
import json
import os
import pathlib
import sqlite3
import stat
import sys
import tempfile
import types
import unittest
from types import SimpleNamespace
from unittest import mock

import comparison_corpus
import hint_corpus
import session_cost as sc

HERE = pathlib.Path(__file__).resolve().parent


def sha(path):
    return hashlib.sha256(pathlib.Path(path).read_bytes()).hexdigest()


def tiny_store(path, rows=()):
    c = sqlite3.connect(path)
    c.executescript("""
        create table observations (id integer primary key, title text, created_at text, deleted_at text);
        create table memory_relations (id integer primary key, created_at text, updated_at text);
    """)
    c.executemany("insert into observations (id, title, created_at, deleted_at) values (?,?,?,?)", rows)
    c.commit()
    c.close()


def case_item(case_id, label, best, injected, tokens=0, bytes_=0, *, prompt=None, source="synthetic", **extra):
    original = {"id": case_id, "created_at": "2026-01-01 00:00:00", "project": "p", "source": source,
                "prompt": f"PROMPT-CONTENT-{case_id}" if prompt is None else prompt,
                "label": label, "best": best}
    item = {"id": case_id, "label": label, "best": best, "source": source, "rc": 0,
            "injected": injected, "tokens": tokens, "bytes": bytes_, "ms": 1,
            "visible": f"SECRET-MEMORY-CONTENT-{case_id}", "input_digest": sc.input_digest(original)}
    item.update(extra)
    return item


def replay_report(items, unit="tokens", score=None):
    return {"unit": unit, "score": sc.score(items) if score is None else score, "items": items}


class Counting(unittest.TestCase):
    def test_a_hook_is_counted_by_its_additional_context_alone(self):
        out = json.dumps({"systemMessage": "for the user", "hookSpecificOutput": {"additionalContext": "for the model"}})
        self.assertEqual(sc.visible_hook_text(out), "for the model")

    def test_plain_text_stdout_is_counted_whole_and_empty_stdout_is_nothing(self):
        self.assertEqual(sc.visible_hook_text("plain text"), "plain text")
        self.assertEqual(sc.visible_hook_text("  \n"), "")
        self.assertEqual(sc.visible_hook_text("{}"), "")

    def test_the_output_schema_is_not_part_of_what_the_model_is_sent(self):
        tool = {"name": "t", "description": "d", "inputSchema": {"type": "object"}, "outputSchema": {"big": "x" * 500}}
        self.assertEqual(sc.model_visible_tool(tool), {"name": "t", "description": "d", "inputSchema": {"type": "object"}})

    def test_the_fallback_unit_says_it_is_not_tokens(self):
        count, unit = sc.make_counter()
        self.assertGreater(count("hello world"), 0)
        self.assertTrue(unit.startswith("tokens") or "bytes/4" in unit)


class Replies(unittest.TestCase):
    def test_the_two_reply_forms_are_counted_apart(self):
        text, structured = sc.call_parts(
            {"result": {"content": [{"type": "text", "text": "hello"}], "structuredContent": {"a": 1}}}, "mem_search")
        self.assertEqual(text, "hello")
        self.assertEqual(structured, '{"a": 1}')

    def test_a_reply_with_only_one_form_counts_the_other_as_nothing(self):
        text, structured = sc.call_parts(
            {"result": {"content": [], "structuredContent": {"x": 1}}}, "mem_context")
        self.assertEqual(text, "")
        self.assertTrue(structured)

    def test_an_error_reply_has_no_measurement_to_take(self):
        with self.assertRaises(sc.ReplyFailed):
            sc.call_parts(
                {"result": {"isError": True, "content": [{"type": "text", "text": "refused: no such project"}]}},
                "mem_save")


class Totals(unittest.TestCase):
    def raw(self, nudge=0):
        return {
            "hooks": {"session_start": 100, "prompts": [10, 0, 0, 20], "post_compaction": 50, "nudge": nudge},
            "mcp": {"mem_context": 200, "mem_search": [10, 20, 30], "mem_save": [5, 7, 9], "schema": 1000,
                    "instructions": 40, "tool_count": 3, "output_schema_not_visible": 4000},
        }

    def test_upfront_adds_the_schemas_and_instructions_that_deferred_leaves_out(self):
        r = sc.session_row(self.raw(), engram=False)
        # 100 + 30 + 50 + (200 + 6 * 20 + 3 * 7) = 521
        self.assertEqual(r["total_deferred"], 521)
        self.assertEqual(r["total_upfront"], 521 + 1000 + 40)
        self.assertEqual(r["prompt_hook_injected"], 2)

    def test_the_structured_half_is_in_the_total_and_reported_beside_it(self):
        raw = self.raw()
        raw["mcp"].update(mem_context_structured=10, mem_search_structured=[5, 5, 5], mem_save_structured=[1, 1, 1])
        r = sc.session_row(raw, engram=False)
        self.assertEqual(r["mem_context_structured"], 10)
        self.assertEqual(r["mem_search_structured_mean"], 5)
        self.assertEqual(r["mem_save_structured_median"], 1)
        # 521 from the text forms, plus 10 + 6 * 5 + 3 * 1 from the structured ones.
        self.assertEqual(r["total_deferred"], 564)

    def test_engram_pays_one_save_nudge_a_session_and_leteo_none(self):
        self.assertEqual(sc.session_row(self.raw(nudge=34), engram=True)["total_deferred"], 521 + 34)
        self.assertEqual(sc.session_row(self.raw(nudge=34), engram=False)["total_deferred"], 521)


class Labels(unittest.TestCase):
    def write(self, text):
        d = tempfile.mkdtemp()
        p = pathlib.Path(d) / "l.tsv"
        p.write_text(text)
        return p

    HEAD = "id\tcreated_at\tproject\tsource\tprompt\tlabel\tbest_memory_ids\n"

    def test_columns_beyond_the_seventh_are_ignored_and_escapes_are_undone(self):
        p = self.write(self.HEAD + "1\t2026-01-01 00:00:00\tp\treal\tline one\\nline two\trelated\t4,5\textra\tcolumns\n")
        (item,) = sc.read_labels(p)
        self.assertEqual(item["best"], [4, 5])
        self.assertEqual(item["prompt"], "line one\nline two")

    def test_an_unknown_label_is_refused_rather_than_scored_as_neither(self):
        p = self.write(self.HEAD + "1\tt\tp\tsynthetic\thello\tmaybe\t\n")
        with self.assertRaises(SystemExit):
            sc.read_labels(p)

    def test_score_separates_silent_named_and_wrong(self):
        res = [
            dict(label="neutral", best=[], injected=[], tokens=0, bytes=0, rc=0, ms=1),
            dict(label="neutral", best=[], injected=[3], tokens=40, bytes=100, rc=0, ms=2),
            dict(label="related", best=[1], injected=[1, 2], tokens=60, bytes=150, rc=0, ms=3),
            dict(label="related", best=[1], injected=[2], tokens=30, bytes=75, rc=0, ms=4),
            dict(label="related", best=[1], injected=[], tokens=0, bytes=0, rc=1, ms=5),
        ]
        s = sc.score(res)
        self.assertEqual((s["neutral_silent"], s["neutral"]), (1, 2))
        self.assertEqual((s["neutral_spoke"], s["related_named"], s["related"], s["related_spoke_wrong"]), (1, 1, 3, 1))
        self.assertEqual((s["tokens_neutral"], s["tokens_total"], s["hook_failures"]), (40, 130, 1))
        # Four memories named, one of them a labelled one: precision counts every
        # line on every prompt, not only the prompts that had a right memory.
        self.assertEqual((s["named"], s["named_right"], s["precision"]), (4, 1, 0.25))
        self.assertEqual((s["bytes_neutral"], s["bytes_total"]), (100, 325))
        # A run that named nothing has no precision, which is not zero: the
        # whole point of the change is that silence and wrong lines are apart.
        silent = sc.score([
            dict(label="neutral", best=[], injected=[], tokens=0, bytes=0, rc=0, ms=1),
            dict(label="related", best=[1], injected=[], tokens=0, bytes=0, rc=0, ms=1),
        ])
        self.assertIsNone(silent["precision"])
        self.assertEqual((silent["named"], silent["named_right"]), (0, 0))

    def test_equal_totals_reveal_changed_cases(self):
        before_items = [
            case_item("neutral-a", "neutral", [], [], 0, 0),
            case_item("neutral-b", "neutral", [], [9], 40, 100),
            case_item("related-a", "related", [1], [1], 50, 120),
            case_item("related-b", "related", [1], [2], 50, 120),
            case_item("related-silent", "related", [1], [], 0, 0),
        ]
        after_items = [
            {**before_items[0], "injected": [9], "tokens": 40, "bytes": 100},
            {**before_items[1], "injected": [], "tokens": 0, "bytes": 0},
            {**before_items[2], "injected": [2]},
            {**before_items[3], "injected": [1]},
            before_items[4],
        ]
        before, after = replay_report(before_items), replay_report(after_items)
        self.assertEqual(sc.score(before_items), sc.score(after_items),
                         "swapping two neutral and two related outcomes preserves every aggregate total")
        report = sc.compare_replays(before, after)
        self.assertEqual([(c["id"], c["from"], c["to"]) for c in report["gains"]],
                         [("neutral-b", "spoke", "silent"), ("related-b", "wrong", "correct")])
        self.assertEqual([(c["id"], c["from"], c["to"]) for c in report["losses"]],
                         [("neutral-a", "silent", "spoke"), ("related-a", "correct", "wrong")])
        self.assertEqual((report["unchanged"], report["cases"]), (1, 5))
        self.assertEqual(report["counts"]["before"]["related_wrong"], 1)
        self.assertEqual(report["counts"]["before"]["related_silent"], 1)
        for key in ("tokens_total", "tokens_neutral", "bytes_total", "bytes_neutral"):
            self.assertEqual(report["cost"][key]["delta"], 0, key)
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            sc.print_paired_report(report)
        text = buf.getvalue()
        for case_id in ("neutral-a", "neutral-b", "related-a", "related-b"):
            self.assertIn(case_id, text)
        self.assertIn("gains: 2", text)
        self.assertIn("losses: 2", text)
        self.assertNotIn("SECRET-MEMORY-CONTENT", text)
        self.assertNotIn("SECRET-MEMORY-CONTENT", json.dumps(report))
        self.assertNotIn("PROMPT-CONTENT", text)
        self.assertNotIn("PROMPT-CONTENT", json.dumps(report))

    def test_the_example_labels_name_the_memories_the_fixture_builder_writes(self):
        # The fixture is the comparison corpus in write order, so id N is the
        # Nth memory. A corpus edit that moves one breaks the labels silently,
        # and the example would score a hit against the wrong memory.
        titles = {i: m["title"] for i, m in enumerate(comparison_corpus.corpus(), 1)}
        rows = (HERE / "session_cost_data" / "labels.example.tsv").read_text().splitlines()[1:]
        self.assertGreater(len(rows), 20)
        for line in rows:
            c = line.split("\t")
            ids = [int(x) for x in c[6].split(",") if x]
            self.assertEqual(" | ".join(titles[i] for i in ids), c[7], line)
        kinds = {line.split("\t")[3] for line in rows}
        self.assertEqual(kinds, {"synthetic", "real"}, "the example should exercise both replay paths")

    def test_the_hint_labels_name_the_memories_the_hint_fixture_writes(self):
        # The hint fixture is `hint_corpus` in write order, so id N is the Nth
        # memory. The two files are edited apart -- the prompts are prose and the
        # memories are code -- so this is what keeps an insert from renaming a
        # hit to the memory below it.
        titles = {i: m["title"] for i, m in enumerate(hint_corpus.corpus(), 1)}
        rows = (HERE / "session_cost_data" / "labels.hint.tsv").read_text(encoding="utf-8").splitlines()[1:]
        self.assertEqual(len(rows), 40)
        labels = [line.split("\t")[5] for line in rows]
        self.assertEqual((labels.count("related"), labels.count("neutral")), (25, 15))
        for line in rows:
            c = line.split("\t")
            ids = [int(x) for x in c[6].split(",") if x]
            self.assertEqual(" | ".join(titles[i] for i in ids), c[7], line)
            self.assertEqual(c[2], "hint-lab", line)
        self.assertEqual({line.split("\t")[3] for line in rows}, {"synthetic"})

    def test_the_committed_inputs_are_what_the_defaults_read(self):
        data = HERE / "session_cost_data"
        self.assertEqual(len(sc.read_lines(data / "prompts.txt")), 20)
        self.assertGreater(len(sc.read_lines(data / "queries.txt")), 5)
        for s in json.loads((data / "saves.json").read_text()):
            self.assertTrue({"title", "content", "type"} <= set(s))


class Names(unittest.TestCase):
    def test_every_global_a_function_loads_exists(self):
        """A renamed helper must fail here, not on the first run that reaches it.

        `call_text` became `call_parts` and `build_fixture` kept calling the
        old name: Python resolves a global when the line runs, so every test
        passed and `--build-fixture` died with a NameError for anyone who used
        it. This reads every function's bytecode, nested ones included, for the
        globals it loads and requires each to be defined in the module or a
        builtin.
        """
        import builtins
        import dis

        missing = set()

        def walk(code, where):
            for ins in dis.get_instructions(code):
                if ins.opname == "LOAD_GLOBAL":
                    name = ins.argval
                    if not hasattr(sc, name) and not hasattr(builtins, name):
                        missing.add(f"{where}: {name}")
            for const in code.co_consts:
                if isinstance(const, types.CodeType):
                    walk(const, f"{where}.{const.co_name}")

        for name, value in vars(sc).items():
            code = getattr(getattr(value, "__func__", value), "__code__", None)
            if code is not None and getattr(value, "__module__", None) == sc.__name__:
                walk(code, name)
            elif isinstance(value, type) and value.__module__ == sc.__name__:
                for attr, member in vars(value).items():
                    member_code = getattr(member, "__code__", None)
                    if member_code is not None:
                        walk(member_code, f"{name}.{attr}")
        self.assertEqual(sorted(missing), [])


class Isolation(unittest.TestCase):
    def test_copy_store_leaves_the_original_byte_for_byte(self):
        d = pathlib.Path(tempfile.mkdtemp())
        tiny_store(d / "a.db", [(1, "t", "2026-01-01 00:00:00", None)])
        before = sha(d / "a.db")
        sc.copy_store(d / "a.db", d / "b.db")
        self.assertEqual(sha(d / "a.db"), before)
        self.assertEqual(sqlite3.connect(d / "b.db").execute("select count(*) from observations").fetchone()[0], 1)
        self.assertEqual(sorted(p.name for p in d.iterdir()), ["a.db", "b.db"])

    def test_a_missing_store_is_named_not_created(self):
        d = pathlib.Path(tempfile.mkdtemp())
        with self.assertRaises(SystemExit):
            sc.copy_store(d / "nope.db", d / "b.db")
        self.assertFalse((d / "nope.db").exists())

    def test_the_variables_that_name_a_real_store_do_not_reach_the_engine(self):
        d = pathlib.Path(tempfile.mkdtemp())
        tiny_store(d / "a.db")
        planted = {"LETEO_DATABASE": "/real/leteo.db", "LETEO_DATA_DIR": "/real", "ENGRAM_DATA_DIR": "/real/engram",
                   "ENGRAM_URL": "http://real", "CLAUDE_CONFIG_DIR": "/real/claude"}
        old = {k: os.environ.get(k) for k in planted}
        os.environ.update(planted)
        try:
            for name in ("leteo", "engram"):
                work = d / name
                work.mkdir()
                eng = sc.Engine(name, "bin", d / "a.db", work, "proj")
                for k, v in eng.env.items():
                    self.assertNotIn("/real", v, f"{name}: {k}={v}")
                self.assertEqual(pathlib.Path(eng.env["HOME"]).parent, work)
        finally:
            for k, v in old.items():
                os.environ.pop(k, None)
                if v is not None:
                    os.environ[k] = v


class TimeCut(unittest.TestCase):
    def test_cut_removes_what_did_not_exist_yet_and_revives_what_was_alive(self):
        d = pathlib.Path(tempfile.mkdtemp())
        tiny_store(d / "a.db", [(1, "old", "2026-01-01 00:00:00", None),
                                (2, "new", "2026-03-01 00:00:00", None),
                                (3, "deleted later", "2026-01-02 00:00:00", "2026-03-05 00:00:00"),
                                (4, "deleted before", "2026-01-02 00:00:00", "2026-01-03 00:00:00")])
        sc.cut_store_to(d / "a.db", "2026-02-01 00:00:00")
        rows = sqlite3.connect(d / "a.db").execute("select id, deleted_at is null from observations order by id").fetchall()
        self.assertEqual(rows, [(1, 1), (3, 1), (4, 0)])


STUB = """#!{python}
import json, sys
if sys.argv[1:3] == ["hook", "user-prompt-submit"]:
    p = json.loads(sys.stdin.read())["prompt"]
    ids = [int(w[1:]) for w in p.split() if w.startswith("#")]
    text = "".join(f"- #{{i}} [x] title\\n" for i in ids)
    print(json.dumps({{"hookSpecificOutput": {{"additionalContext": text}}}}) if ids else "")
"""


class EndToEnd(unittest.TestCase):
    def test_labels_mode_replays_a_stub_hook_over_a_copy_and_scores_it(self):
        d = pathlib.Path(tempfile.mkdtemp())
        stub = d / "leteo"
        stub.write_text(STUB.format(python=sys.executable))
        stub.chmod(stub.stat().st_mode | stat.S_IEXEC)
        tiny_store(d / "store.db", [(1, "m", "2026-01-01 00:00:00", None)])
        before = sha(d / "store.db")
        (d / "l.tsv").write_text(
            "id\tcreated_at\tproject\tsource\tprompt\tlabel\tbest_memory_ids\n"
            "s1\tx\tp\tsynthetic\tthe answer is #1\trelated\t1\n"
            "s2\tx\tp\tsynthetic\tok thanks\tneutral\t\n"
            "s3\tx\tp\tsynthetic\tnoise #9\tneutral\t\n"
            "1\t2026-02-01 00:00:00\tp\treal\tcut then ask #1\trelated\t1\n")
        out = d / "out.json"
        sc.main(["--leteo-bin", str(stub), "--leteo-store", str(d / "store.db"),
                 "--labels", str(d / "l.tsv"), "--json", str(out)])
        s = json.loads(out.read_text())["score"]
        self.assertEqual((s["neutral_silent"], s["neutral"]), (1, 2))
        self.assertEqual((s["related_named"], s["related"]), (2, 2))
        self.assertEqual(s["hook_failures"], 0)
        self.assertEqual(sha(d / "store.db"), before, "the store that was given must not change")


FAILING_STUB = """#!{python}
import sys
sys.stderr.write("boom: {why}\\nsecond line\\n")
sys.exit(3)
"""


class HookFailure(unittest.TestCase):
    """A hook that exits non-zero has produced no measurement, not a quiet one."""

    def setup(self, why):
        d = pathlib.Path(tempfile.mkdtemp())
        stub = d / "leteo"
        stub.write_text(FAILING_STUB.format(python=sys.executable, why=why))
        stub.chmod(stub.stat().st_mode | stat.S_IEXEC)
        tiny_store(d / "store.db")
        return d, stub

    def run_failing(self, d, stub, extra):
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            with self.assertRaises(SystemExit) as ctx:
                sc.main(["--leteo-bin", str(stub), "--leteo-store", str(d / "store.db"), *extra])
        return str(ctx.exception.code), buf.getvalue()

    def test_session_mode_names_the_failed_hook_and_prints_no_table(self):
        d, stub = self.setup("session")
        prompts = d / "p.txt"
        prompts.write_text("one prompt\n")
        msg, out = self.run_failing(d, stub, ["--prompts", str(prompts)])
        self.assertIn("leteo: start hook exited 3: boom: session", msg)
        self.assertIn("one prompt", msg)
        self.assertNotIn("second line", msg)
        self.assertEqual(out, "", "no table may be printed for a measurement with a failed hook")

    def test_labels_mode_names_the_failed_prompt_and_prints_no_score(self):
        d, stub = self.setup("labels")
        (d / "l.tsv").write_text(
            "id\tcreated_at\tproject\tsource\tprompt\tlabel\tbest_memory_ids\n"
            "s2\tx\tp\tsynthetic\tok thanks\tneutral\t\n")
        msg, out = self.run_failing(d, stub, ["--labels", str(d / "l.tsv")])
        self.assertIn("prompt 'ok thanks' exited 3: boom: labels", msg)
        self.assertEqual(out, "")

    def test_paired_report_refuses_a_replay_that_recorded_a_failed_hook(self):
        good = case_item("c1", "neutral", [], [])
        failed = {**good, "rc": 3}
        with self.assertRaisesRegex(sc.ReplayError, "failed hook"):
            sc.compare_replays(replay_report([good]), replay_report([failed]))
        bad_score = replay_report([good], score={**sc.score([good]), "hook_failures": 1})
        with self.assertRaisesRegex(sc.ReplayError, "failed hook"):
            sc.compare_replays(replay_report([good]), bad_score)


class PairedReplay(unittest.TestCase):
    """The offline comparator over two labelled replay JSON results."""

    def test_wrong_suggestion_and_silence_are_distinct_outcomes(self):
        before = [
            case_item("correct", "related", [1], [1]),
            case_item("wrong", "related", [1], [2]),
            case_item("silent", "related", [1], []),
        ]
        after = [
            {**before[0], "injected": []},
            {**before[1], "injected": []},
            {**before[2], "injected": [2]},
        ]
        report = sc.compare_replays(replay_report(before), replay_report(after))
        self.assertEqual((report["counts"]["before"]["related_wrong"],
                          report["counts"]["before"]["related_silent"],
                          report["counts"]["after"]["related_wrong"],
                          report["counts"]["after"]["related_silent"]), (1, 1, 1, 2))
        self.assertEqual([(c["id"], c["from"], c["to"]) for c in report["gains"]],
                         [("wrong", "wrong", "silent")])
        self.assertEqual([(c["id"], c["from"], c["to"]) for c in report["losses"]],
                         [("correct", "correct", "silent"), ("silent", "silent", "wrong")])
        self.assertEqual(sc.case_outcome(before[1]), "wrong")
        self.assertEqual(sc.case_outcome(before[2]), "silent")

    def test_rejects_reused_ids_with_changed_inputs_duplicate_ids_and_case_sets(self):
        base = case_item("c1", "related", [1], [1])
        other = case_item("c2", "neutral", [], [])
        report = replay_report([base, other])
        with self.subTest("changed prompt at reused id"):
            changed = case_item("c1", "related", [1], [1], prompt="PROMPT-CONTENT-other")
            with self.assertRaisesRegex(sc.ReplayError, "input fields"):
                sc.compare_replays(report, replay_report([changed, other]))
        for field, value, message in (
                ("label", "neutral", "changed its label"),
                ("best", [2], "changed its expected ids"),
                ("source", "real", "changed its source")):
            with self.subTest(field=field):
                changed = {**base, field: value}
                if field == "label":
                    changed["best"] = []
                with self.assertRaisesRegex(sc.ReplayError, message):
                    sc.compare_replays(report, replay_report([changed, other]))
        with self.subTest("duplicate id"):
            with self.assertRaisesRegex(sc.ReplayError, "duplicate case id"):
                sc.compare_replays(report, replay_report([base, base]))
        with self.subTest("mismatched case set"):
            with self.assertRaisesRegex(sc.ReplayError, "different case sets"):
                sc.compare_replays(report, replay_report([base]))
        with self.subTest("incompatible units"):
            with self.assertRaisesRegex(sc.ReplayError, "incompatible units"):
                sc.compare_replays(report, replay_report([base, other], unit="bytes/4"))
        with self.subTest("older result without a digest"):
            old = {k: v for k, v in base.items() if k != "input_digest"}
            with self.assertRaisesRegex(sc.ReplayError, "lacks an input_digest"):
                sc.compare_replays(replay_report([old, other]), report)
        with self.subTest("incomplete input"):
            with self.assertRaisesRegex(sc.ReplayError, "incomplete"):
                sc.compare_replays({"unit": "tokens", "items": [base]}, report)
            with self.assertRaisesRegex(sc.ReplayError, "incomplete"):
                missing_field = replay_report([base, {k: v for k, v in other.items() if k != "tokens"}],
                                              score=report["score"])
                sc.compare_replays(missing_field, report)

    def test_identical_replays_report_no_changes(self):
        items = [case_item("neutral", "neutral", [], []),
                 case_item("spoke", "neutral", [], [3], 20, 50),
                 case_item("correct", "related", [1], [1], 30, 70),
                 case_item("wrong", "related", [1], [2], 30, 70),
                 case_item("silent", "related", [1], [], 0, 0)]
        report = sc.compare_replays(replay_report(items), replay_report(list(items)))
        self.assertEqual((report["gains"], report["losses"], report["unchanged"]), ([], [], 5))
        self.assertEqual(report["counts"]["before"], report["counts"]["after"])
        for cost in report["cost"].values():
            self.assertEqual((cost["before"], cost["after"], cost["delta"]),
                             (cost["before"], cost["before"], 0))
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            sc.print_paired_report(report)
        self.assertIn("no changed cases", buf.getvalue())
        self.assertNotIn("SECRET-MEMORY-CONTENT", buf.getvalue())
        self.assertNotIn("SECRET-MEMORY-CONTENT", json.dumps(report))
        self.assertNotIn("PROMPT-CONTENT", buf.getvalue())
        self.assertNotIn("PROMPT-CONTENT", json.dumps(report))

    def test_compare_cli_reads_two_replay_json_files_and_writes_the_report(self):
        d = pathlib.Path(tempfile.mkdtemp())
        before = [case_item("c1", "neutral", [], [7], 20, 50)]
        after = [{**before[0], "injected": []}]
        before_path, after_path, out_path = d / "before.json", d / "after.json", d / "paired.json"
        before_path.write_text(json.dumps(replay_report(before)))
        after_path.write_text(json.dumps(replay_report(after)))
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            sc.main(["--compare", str(before_path), str(after_path), "--json", str(out_path)])
        self.assertIn("c1  neutral: spoke -> silent", buf.getvalue())
        self.assertIn("c1", buf.getvalue())
        self.assertNotIn("SECRET-MEMORY-CONTENT", buf.getvalue())
        self.assertNotIn("PROMPT-CONTENT", buf.getvalue())
        saved = json.loads(out_path.read_text())
        self.assertEqual([c["id"] for c in saved["gains"]], ["c1"])
        self.assertNotIn("SECRET-MEMORY-CONTENT", out_path.read_text())
        self.assertNotIn("PROMPT-CONTENT", out_path.read_text())
        with self.subTest("unreadable input"):
            with self.assertRaises(SystemExit) as caught:
                sc.main(["--compare", str(d / "missing.json"), str(after_path)])
            self.assertIn("cannot read before replay", str(caught.exception.code))

    def test_replay_attaches_a_stable_digest_of_the_original_input_fields(self):
        def hook(_kind, _sid, **kwargs):
            text = "- #1 [x] title\n"
            return json.dumps({"hookSpecificOutput": {"additionalContext": text}}), "", 0, 1

        d = pathlib.Path(tempfile.mkdtemp())
        engine = SimpleNamespace(db=None, cwd=d / "work", hook=hook)
        item = {"id": "c1", "created_at": "2026-01-01 00:00:00", "project": "p",
                "source": "synthetic", "prompt": "ask #1", "label": "related", "best": [1]}
        result = sc.replay(engine, [item], len)
        self.assertEqual(result[0]["input_digest"], sc.input_digest(item))
        changed = dict(item, prompt="ask differently #1")
        changed_result = sc.replay(engine, [changed], len)
        self.assertNotEqual(result[0]["input_digest"], changed_result[0]["input_digest"])


class FailedReply(unittest.TestCase):
    """An error reply fails the run instead of being printed as a cheap one.

    `call_parts` raises, `parts()` inside `mcp_measure` records it, and
    `refuse_failed_measurement` is what makes the process non-zero — three steps
    on either side of a process boundary. The unit test above proves the first
    and this one drives the other two together, which is the acceptance
    criterion: a refused `mem_save` must not come out as a save that cost almost
    nothing.
    """

    class StubMcp:
        """A server whose `mem_save` is refused and whose other calls answer."""

        def __init__(self, cmd, cwd, env):
            self.calls = []

        def request(self, method, params):
            if method == "initialize":
                return {"result": {"instructions": ""}}
            if method == "tools/list":
                return {"result": {"tools": []}}
            if method == "tools/call":
                self.calls.append(params["name"])
                if params["name"] == "mem_save":
                    return {"result": {"isError": True,
                                       "content": [{"type": "text", "text": "no session open"}]}}
                return {"result": {"content": [{"type": "text", "text": "ok"}]}}
            raise AssertionError(f"unexpected request {method}")

        def notify(self, method):
            pass

        def close(self):
            pass

    def test_a_refused_save_stops_the_run_and_prints_no_table(self):
        engine = SimpleNamespace(name="leteo", cwd=None, env={}, project="p", failures=[],
                                 mcp_cmd=lambda: [])
        engine.refuse_failed_measurement = types.MethodType(sc.Engine.refuse_failed_measurement, engine)
        with mock.patch.object(sc, "Mcp", self.StubMcp):
            with self.assertRaises(SystemExit) as caught:
                sc.mcp_measure(engine, ["q"], [{"title": "t", "content": "c"}], len, {})
        self.assertNotEqual(caught.exception.code, 0, "a failed reply must not exit 0")
        self.assertIn("mem_save answered with an error", str(caught.exception.code))
        self.assertIn("measurement failed, no result printed", str(caught.exception.code))


class PreviewFollowup(unittest.TestCase):
    """The synthetic preview arms and their follow-up fetch accounting."""

    def page(self, rows):
        return {"project": "p", "project_source": "dir_basename", "count": len(rows), "results": rows}

    def row(self, ident, content=None, **extra):
        row = {"id": ident, "type": "discovery", "title": f"row {ident}"}
        if content is not None:
            row["content"] = content
            row["content_truncated"] = True
        row.update(extra)
        return row

    def test_hidden_second_row_charges_fetch(self):
        rows = [self.row(1, "row one body"), self.row(2, "row two only-evidence")]
        labels = [{"id": "second", "query": "q", "target": 2, "evidence": "only-evidence"}]
        fetches = []

        def search(_query):
            return sc.preview_reply_parts(self.page(rows))

        def fetch(ident):
            fetches.append(ident)
            text = json.dumps({"observation": {"id": ident, "content": "row two only-evidence"}},
                              separators=(",", ":"))
            return text, json.dumps({"observation": {"id": ident, "content": "row two only-evidence"}})

        three = sc.run_preview_arm("three", labels, search, fetch, len)
        one = sc.run_preview_arm("one", labels, search, fetch, len)
        self.assertEqual(three[0]["outcome"], "page")
        self.assertFalse(three[0]["fetched"])
        self.assertEqual(one[0]["outcome"], "fetch")
        self.assertTrue(one[0]["fetched"])
        self.assertEqual(fetches, [2])
        self.assertEqual(sc.summarize_preview_arm("three", three)["extra_calls"], 0)
        self.assertEqual(sc.summarize_preview_arm("one", one)["extra_calls"], 1)
        self.assertEqual(sc.summarize_preview_arm("one", one)["hits"], 1)

    def test_page_uses_supplied_wire_text_without_reserializing(self):
        rows = [self.row(1, "wire evidence")]
        payload = self.page(rows)
        _, structured = sc.preview_reply_parts(payload)
        raw_text = "actual reply text with wire evidence"
        labels = [{"id": "t", "query": "q", "target": 1, "evidence": "wire evidence"}]
        result = sc.run_preview_arm("three", labels, lambda _q: (raw_text, structured),
                                    lambda _i: ("", ""), len)
        self.assertEqual(result[0]["outcome"], "page")
        self.assertEqual(result[0]["page_text_cost"], len(raw_text))
        self.assertNotEqual(len(raw_text), len(sc.preview_reply_parts(payload)[0]))

    def test_titles_arm_removes_every_preview_and_charges_fetch(self):
        rows = [self.row(1, "row one title-hit"), self.row(2, "row two body")]
        labels = [{"id": "title", "query": "q", "target": 1, "evidence": "title-hit"}]
        search = lambda _q: sc.preview_reply_parts(self.page(rows))
        fetch = lambda ident: sc.preview_reply_parts({"observation": {"id": ident, "content": "title-hit"}})
        three = sc.run_preview_arm("three", labels, search, fetch, len)
        titles = sc.run_preview_arm("titles", labels, search, fetch, len)
        self.assertEqual(three[0]["outcome"], "page")
        self.assertEqual(titles[0]["outcome"], "fetch")
        self.assertEqual(sc.summarize_preview_arm("titles", titles)["extra_calls"], 1)
        self.assertLess(titles[0]["page_text_cost"], three[0]["page_text_cost"])
        self.assertNotIn("content", sc.arm_page(self.page(rows), "titles", set())["results"][0])

    def test_missing_targets_and_evidence_outside_previews(self):
        rows = [
            self.row(1, "preview cut before the evidence"),
            self.row(2, "row two body"),
            self.row(3, "row three body"),
            self.row(4),
        ]
        labels = [
            {"id": "late", "query": "q", "target": 1, "evidence": "deep-phrase"},
            {"id": "outside", "query": "q", "target": 4, "evidence": "row-four-phrase"},
            {"id": "missing", "query": "q", "target": 99, "evidence": "missing-phrase"},
            {"id": "empty-fetch", "query": "q", "target": 2, "evidence": "never-present"},
        ]
        full = {
            1: "preview cut before the evidence and deep-phrase later",
            2: "row two body",
            4: "row four row-four-phrase body",
        }
        fetches = []

        def search(_query):
            return sc.preview_reply_parts(self.page(rows))

        def fetch(ident):
            fetches.append(ident)
            content = full.get(ident, "")
            text = json.dumps({"observation": {"id": ident, "content": content}}, separators=(",", ":"))
            return text, json.dumps({"observation": {"id": ident, "content": content}})

        result = sc.run_preview_arm("three", labels, search, fetch, len)
        self.assertEqual([r["outcome"] for r in result], ["fetch", "fetch", "missing", "fetch-miss"])
        self.assertEqual(fetches, [1, 4, 2], "a missing target id must not be fetched")
        arm = sc.summarize_preview_arm("three", result)
        self.assertEqual((arm["hits"], arm["fetch_hits"], arm["misses"], arm["extra_calls"]), (2, 2, 2, 3))

    def test_omit_repeated_preview_requires_unchanged_identity_and_caveats(self):
        warning = [{"relation": "superseded_by", "other_id": 8, "other_title": "newer"}]
        base = self.row(7, "same preview body")
        seen = set()
        first = sc.arm_page(self.page([base]), "omit-repeated", seen)
        repeated = sc.arm_page(self.page([base]), "omit-repeated", seen)
        self.assertIn("content", first["results"][0])
        self.assertNotIn("content", repeated["results"][0])
        for change in ({"revision_count": 2}, {"project": "other"}, {"caveats": warning}):
            changed_seen = set()
            sc.arm_page(self.page([base]), "omit-repeated", changed_seen)
            changed = sc.arm_page(self.page([dict(base, **change)]), "omit-repeated", changed_seen)
            row = changed["results"][0]
            self.assertIn("content", row, f"changed {change} must not reuse an earlier preview")
            if "caveats" in change:
                self.assertEqual(row["caveats"], warning)
                self.assertIn("superseded_by", json.dumps(row))
                self.assertIn("superseded_by", sc.preview_reply_parts(changed)[0])

    def test_report_reports_costs_hits_extra_calls_and_zero_hit_arms(self):
        rows = [self.row(1, "page has hit-phrase"), self.row(2, "row two fetch-phrase")]
        labels = [
            {"id": "page", "query": "q", "target": 1, "evidence": "hit-phrase"},
            {"id": "fetch", "query": "q", "target": 2, "evidence": "fetch-phrase"},
        ]

        def search(_query):
            return sc.preview_reply_parts(self.page(rows))

        def fetch(ident):
            text = json.dumps({"observation": {"id": ident, "content": "fetch-phrase"}}, separators=(",", ":"))
            return text, json.dumps({"observation": {"id": ident, "content": "fetch-phrase"}})

        report = sc.preview_report(labels, search, fetch, len, "tokens", arms=("three", "one"))
        three, one = report["arms"]["three"], report["arms"]["one"]
        self.assertEqual((three["hits"], three["page_hits"], three["fetch_hits"], three["extra_calls"]),
                         (2, 2, 0, 0))
        self.assertEqual((one["hits"], one["page_hits"], one["fetch_hits"], one["extra_calls"]),
                         (2, 1, 1, 1))
        self.assertGreater(three["structured_cost"], three["text_cost"])
        for arm in (three, one):
            self.assertEqual(arm["total_cost"], arm["text_cost"] + arm["structured_cost"])
            self.assertEqual(arm["text_cost_per_hit"], arm["text_cost"] / arm["hits"])
            self.assertEqual(arm["structured_cost_per_hit"], arm["structured_cost"] / arm["hits"])
            self.assertEqual(arm["total_cost_per_hit"], arm["total_cost"] / arm["hits"])
        self.assertEqual(one["break_even_fetch_total"],
                         (three["page_total_cost"] - one["page_total_cost"])
                         / (one["extra_calls"] - three["extra_calls"]))
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            sc.print_preview_report(report)
        self.assertIn("break-even mean fetch cost vs three", buf.getvalue())

        missed = sc.preview_report(
            [{"id": "missing", "query": "q", "target": 99, "evidence": "nope"}],
            search, fetch, len, "~tokens (bytes/4, tiktoken not available)", arms=("three",))
        arm = missed["arms"]["three"]
        self.assertEqual((arm["hits"], arm["misses"], arm["extra_calls"]), (0, 1, 0))
        self.assertIsNone(arm["text_cost_per_hit"])
        self.assertIsNone(arm["structured_cost_per_hit"])
        self.assertIsNone(arm["total_cost_per_hit"])
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            sc.print_preview_report(missed)
        self.assertIn("unavailable (no evidence hits)", buf.getvalue())
        self.assertIn("(estimate)", buf.getvalue())

    def test_fixture_labels_cover_required_cases(self):
        memories = {m["key"]: m for m in sc.PREVIEW_FIXTURE_MEMORIES}
        labels = {label["id"]: label for label in sc.PREVIEW_FIXTURE_LABELS}
        self.assertTrue({"row-one", "row-two", "row-three-late", "row-four", "row-five", "missing"} <= set(labels))
        for label in labels.values():
            self.assertIn(label["evidence"], memories[label["target"]]["content"])
        self.assertGreater(memories["row-three"]["content"].index("latephrasethree"), 400)
        self.assertNotIn("previewfixture", memories["unrelated"]["content"])
        self.assertIn("repeated-row-one", labels)


class PreviewCli(unittest.TestCase):
    """The --preview-followup CLI path, including failed replies and serializer drift."""

    class StubMcp:
        def __init__(self, fail_tool=None, bad_search_serializer=False):
            self.fail_tool = fail_tool
            self.bad_search_serializer = bad_search_serializer
            self.saved = 0

        def reply(self, payload, raw_text=None):
            text = raw_text if raw_text is not None else sc.preview_reply_parts(payload)[0]
            return {"result": {"content": [{"type": "text", "text": text}],
                               "structuredContent": payload}}

        def request(self, method, params):
            if method == "initialize":
                return {"result": {"instructions": ""}}
            if method != "tools/call":
                raise AssertionError(f"unexpected request {method}")
            name, arguments = params["name"], params.get("arguments", {})
            if name == "mem_save":
                self.saved += 1
                return self.reply({"observation": {"id": self.saved}})
            if name == self.fail_tool:
                return {"result": {"isError": True, "content": [{"type": "text", "text": "boom"}]}}
            memories = {i + 1: m for i, m in enumerate(sc.PREVIEW_FIXTURE_MEMORIES)}
            if name == "mem_search":
                rows = []
                for ident in range(1, 6):
                    row = {"id": ident, "type": "discovery", "title": memories[ident]["title"]}
                    if ident <= 3:
                        row["content"] = memories[ident]["content"]
                        row["content_truncated"] = True
                    rows.append(row)
                payload = {"project": sc.PREVIEW_FIXTURE_PROJECT, "project_source": "dir_basename",
                           "count": len(rows), "results": rows}
                return self.reply(payload, "different text" if self.bad_search_serializer else None)
            if name == "mem_get_observation":
                ident = arguments["id"]
                content = memories[ident]["content"] if ident in memories else ""
                return self.reply({"observation": {"id": ident, "content": content},
                                   "directory": "/tmp"})
            raise AssertionError(f"unexpected tool {name}")

        def notify(self, method):
            pass

        def close(self):
            pass

    class FakeEngine:
        created = []

        def __init__(self, name, binary, store, work, project, **kwargs):
            self.bin = "leteo"
            self.cwd = work
            self.env = {}
            self.failures = []
            PreviewCli.FakeEngine.created.append(self)

        def mcp_cmd(self):
            return []

        def refuse_failed_measurement(self):
            if self.failures:
                sys.exit("measurement failed, no result printed:\n  " + "\n  ".join(self.failures))

    def run_main(self, *extra, fail_tool=None, bad_search_serializer=False):
        PreviewCli.FakeEngine.created = []
        buf = io.StringIO()
        stub = lambda cmd, cwd, env: PreviewCli.StubMcp(fail_tool, bad_search_serializer)
        with mock.patch.object(sc, "Engine", PreviewCli.FakeEngine), \
                mock.patch.object(sc, "empty_store", lambda work, binary: work / "seed.db"), \
                mock.patch.object(sc, "Mcp", stub), \
                mock.patch.object(sc.subprocess, "run", lambda *a, **k: SimpleNamespace(stdout="leteo 0.0 test\n")):
            with contextlib.redirect_stdout(buf):
                try:
                    result = sc.main(["--preview-followup", *extra])
                except SystemExit as exited:
                    return exited, buf.getvalue(), None
        return None, buf.getvalue(), result

    def test_cli_runs_the_fixture_and_writes_json(self):
        d = pathlib.Path(tempfile.mkdtemp())
        out = d / "report.json"
        exited, printed, _ = self.run_main("--json", str(out))
        self.assertIsNone(exited)
        self.assertIn("Synthetic preview follow-up fixture", printed)
        report = json.loads(out.read_text())
        self.assertEqual(report["version"], "leteo 0.0 test")
        self.assertEqual(set(report["arms"]), {"three", "one", "titles", "omit-repeated"})
        self.assertEqual(PreviewCli.FakeEngine.created[-1].failures, [])

    def test_failed_replies_and_serializer_drift_are_refused_before_reporting(self):
        for kwargs in ({"fail_tool": "mem_search"}, {"fail_tool": "mem_get_observation"},
                       {"bad_search_serializer": True}):
            with self.subTest(**kwargs):
                exited, printed, _ = self.run_main(**kwargs)
                self.assertIsNotNone(exited, "a failed or drifted reply must stop the run")
                message = str(exited.code)
                self.assertNotEqual(exited.code, 0)
                self.assertIn("measurement failed, no result printed", message)
                self.assertIn("leteo: ", message)
                self.assertEqual(printed, "")


if __name__ == "__main__":
    unittest.main()
