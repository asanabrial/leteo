"""Self-checks for opening_coverage.py, on fixtures and temporary databases.

    python3 -m unittest discover -s tools/memory-bench -p 'test_*.py'

No real store and no `~/.leteo` are touched: every database here is built under
`tempfile`, and the end-to-end case injects its block and search instead of
starting a binary.
"""

import contextlib
import io
import pathlib
import re
import sqlite3
import tempfile
import unittest
from unittest import mock

import opening_coverage as oc

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[1]


def observation(oid, created_at="2026-01-01 10:00:00", project="alpha", **changes):
    row = {
        "id": oid,
        "sync_id": f"sync-{oid}",
        "session_id": "s1",
        "project": project,
        "kind": "decision",
        "title": f"Memory {oid}",
        "created_at": created_at,
        "deleted_at": None,
        "pinned": False,
        "superseded": [],
    }
    row.update(changes)
    return row


def block(directive="## Leteo memory — active\n\nwrite memories", also=(2, 3), verdict=True):
    lines = [directive, "", "## Memory from Previous Sessions", "", "### Pinned",
             "- #1 [decision] A pin", "", "### Also remembered — fetch with mem_get_observation"]
    lines += [f"- #{oid} [decision] Memory {oid}" for oid in also]
    lines += ["", "- (cut to 4000 bytes; prompts not shown - ask for memories with mem_search)", ""]
    if verdict:
        lines += ["## Waiting on a verdict — settle these now, silently", "", "- `judgment-1`",
                  "  - #4 [decision] One side"]
    return "\n".join(lines) + "\n"


class Sections(unittest.TestCase):
    def test_only_the_also_remembered_section_names_titles(self):
        ids = oc.also_ids(block(also=(2, 3)))
        self.assertEqual(ids, [2, 3])
        self.assertNotIn(1, ids, "a pinned title is not one of the newest thirty")

    def test_a_caveat_line_under_a_title_is_not_another_title(self):
        text = block(also=(2,))
        text = text.replace("- #2 [decision] Memory 2\n",
                            "- #2 [decision] Memory 2\n  (supersedes #9: the other one)\n")
        self.assertEqual(oc.also_ids(text), [2])

    def test_the_sections_are_split_where_the_block_says(self):
        text = block(also=(2, 3))
        parts = oc.split_block(text)
        self.assertEqual(parts["directive"], "## Leteo memory — active\n\nwrite memories")
        self.assertTrue(parts["block"].startswith(oc.BLOCK_START))
        self.assertNotIn(oc.VERDICT_START, parts["block"])
        self.assertTrue(parts["verdict"].startswith(oc.VERDICT_START))
        self.assertIn("#3", parts["also"])
        self.assertNotIn("#1", parts["also"])
        self.assertLess(oc.bytes_of(parts["also"]), oc.bytes_of(parts["block"]))

    def test_an_empty_project_has_no_sections_rather_than_a_parse_failure(self):
        parts = oc.split_block("")
        self.assertEqual(parts, {"directive": "", "block": "", "also": "", "verdict": ""})


class Rendering(unittest.TestCase):
    def test_a_title_is_folded_and_cut_the_way_the_block_cuts_it(self):
        self.assertEqual(oc.truncate_words("a  b\n c"), "a b c")
        self.assertEqual(oc.truncate_words("x" * 200, 10), "xxxxxxx...")
        cut = oc.truncate_words("word " * 60)
        self.assertLessEqual(len(cut), oc.TITLE_CHARS)
        self.assertTrue(cut.endswith("..."))
        self.assertFalse(cut[:-3].endswith(" "), "the cut lands on a word boundary")

    def test_the_title_bound_is_the_one_the_rust_block_prints(self):
        source = (ROOT / "src" / "memory" / "normalize.rs").read_text()
        found = re.search(r"const TITLE_CHARS: usize = (\d+);", source)
        self.assertIsNotNone(found, "TITLE_CHARS is no longer a const in normalize.rs")
        self.assertEqual(oc.TITLE_CHARS, int(found.group(1)))

    def test_entries_are_rendered_in_the_blocks_own_shape(self):
        entries = [{"id": 7, "kind": "bugfix", "title": "  a   b  "}]
        self.assertEqual(oc.render_entries(entries), "- #7 [bugfix] a b\n")
        self.assertEqual(oc.render_entries([]), "")


class Selection(unittest.TestCase):
    def test_the_newest_list_drops_pinned_summaries_deleted_future_and_superseded(self):
        when = "2026-02-01 00:00:00"
        rows = [
            observation(1, pinned=True),
            observation(2, kind=oc.SESSION_SUMMARY),
            observation(3, deleted_at="2026-01-02 00:00:00"),
            observation(4, created_at="2026-03-01 00:00:00"),
            observation(5, superseded=[{
                "relation_created": "2026-01-20 00:00:00",
                "relation_updated": "2026-01-20 00:00:00",
                "source_created": "2026-01-20 00:00:00",
                "source_deleted": None,
            }]),
            observation(6, created_at="2026-01-20 00:00:00"),
            observation(7, created_at="2026-01-25 00:00:00"),
            observation(8, project="beta", created_at="2026-01-26 00:00:00"),
        ]
        self.assertEqual([row["id"] for row in oc.newest(rows, "alpha", when, 10)], [7, 6])
        self.assertEqual([row["id"] for row in oc.newest(rows, "alpha", when, 1)], [7])
        shelves = [observation(oid, pinned=True) for oid in range(1, 6)]
        self.assertEqual([row["id"] for row in oc.pinned(shelves, "alpha", when, 3)], [5, 4, 3])

    def test_a_relation_recorded_after_the_prompt_did_not_hide_it_then(self):
        when = "2026-01-10 00:00:00"
        later = observation(1, created_at="2026-01-01 00:00:00", superseded=[{
            "relation_created": "2026-02-01 00:00:00",
            "relation_updated": "2026-02-01 00:00:00",
            "source_created": "2026-02-01 00:00:00",
            "source_deleted": None,
        }])
        self.assertEqual([row["id"] for row in oc.newest([later], "alpha", when, 10)], [1])

    def test_the_last_session_is_the_one_that_started_before_this_prompt_s_session(self):
        sessions = {
            "s1": {"id": "s1", "project": "alpha", "started_at": "2026-01-01 09:00:00"},
            "s2": {"id": "s2", "project": "alpha", "started_at": "2026-01-02 09:00:00"},
            "s3": {"id": "s3", "project": "beta", "started_at": "2026-01-03 09:00:00"},
            "s4": {"id": "s4", "project": "alpha", "started_at": "2026-01-02 08:00:00"},
        }
        rows = [observation(1, session_id="s1", created_at="2026-01-01 10:00:00"),
                observation(2, session_id="s4", created_at="2026-01-02 08:30:00")]
        first_memory = oc.session_first_memory(rows)
        prompt = {"session_id": "s2", "project": "alpha", "created_at": "2026-01-02 10:00:00"}
        self.assertEqual(oc.previous_session(sessions, prompt, first_memory), "s4")
        first = {"session_id": "s1", "project": "alpha", "created_at": "2026-01-01 10:00:00"}
        self.assertIsNone(oc.previous_session(sessions, first, first_memory))

    def test_a_session_that_started_and_saved_nothing_is_not_the_last_session(self):
        sessions = {
            "s1": {"id": "s1", "project": "alpha", "started_at": "2026-01-01 09:00:00"},
            "empty": {"id": "empty", "project": "alpha", "started_at": "2026-01-01 12:00:00"},
            "s2": {"id": "s2", "project": "alpha", "started_at": "2026-01-02 09:00:00"},
        }
        rows = [observation(1, session_id="s1", created_at="2026-01-01 10:00:00")]
        prompt = {"session_id": "s2", "project": "alpha", "created_at": "2026-01-02 10:00:00"}
        self.assertEqual(oc.previous_session(sessions, prompt, oc.session_first_memory(rows)), "s1")

    def test_the_previous_session_carries_only_its_own_live_memories(self):
        sessions = {
            "s1": {"id": "s1", "project": "alpha", "started_at": "2026-01-01 09:00:00"},
            "s2": {"id": "s2", "project": "alpha", "started_at": "2026-01-02 09:00:00"},
        }
        rows = [
            observation(1, session_id="s1", created_at="2026-01-01 10:00:00"),
            observation(2, session_id="s1", created_at="2026-01-01 11:00:00"),
            observation(3, session_id="s2", created_at="2026-01-02 10:00:00"),
            observation(4, session_id="s1", deleted_at="2026-01-02 00:00:00"),
        ]
        prompt = {"session_id": "s2", "project": "alpha", "created_at": "2026-01-02 10:00:00"}
        first_memory = oc.session_first_memory(rows)
        self.assertEqual(
            [row["id"] for row in oc.previous_memories(rows, sessions, prompt, first_memory)], [2, 1]
        )


class Sample(unittest.TestCase):
    def fixture(self):
        sessions = {
            "a1": {"id": "a1", "project": "alpha", "started_at": "2026-01-02 09:00:00"},
            "a2": {"id": "a2", "project": "alpha", "started_at": "2026-01-04 09:00:00"},
            "a3": {"id": "a3", "project": "alpha", "started_at": "2026-01-03 09:00:00"},
            "b1": {"id": "b1", "project": "beta", "started_at": "2026-01-02 09:00:00"},
            "g1": {"id": "g1", "project": "gamma", "started_at": "2026-01-01 09:00:00"},
        }
        prompts = [
            {"id": 1, "session_id": "a1", "project": "alpha", "content": "first", "created_at": "2026-01-02 10:00:00"},
            {"id": 2, "session_id": "a1", "project": "alpha", "content": "second", "created_at": "2026-01-02 11:00:00"},
            {"id": 3, "session_id": "a2", "project": "alpha", "content": "third", "created_at": "2026-01-04 10:00:00"},
            # a3's own session saved nothing before this prompt, but alpha had:
            # the rule is project-wide, so a3 is sampled.
            {"id": 4, "session_id": "a3", "project": "alpha", "content": "fourth", "created_at": "2026-01-03 10:00:00"},
            {"id": 5, "session_id": "b1", "project": "beta", "content": "fifth", "created_at": "2026-01-02 10:00:00"},
            # gamma's only memory is written after this prompt, so gamma had
            # nothing to find and g1 is not sampled.
            {"id": 6, "session_id": "g1", "project": "gamma", "content": "sixth", "created_at": "2026-01-01 10:00:00"},
        ]
        rows = [
            observation(10, project="alpha", session_id="a1", created_at="2026-01-01 10:00:00"),
            observation(11, project="alpha", session_id="a1", created_at="2026-01-01 11:00:00"),
            observation(12, project="alpha", session_id="a2", created_at="2026-01-03 10:00:00"),
            observation(13, project="beta", session_id="b1", created_at="2026-01-01 10:00:00"),
            observation(14, project="gamma", session_id="g1", created_at="2026-01-02 10:00:00"),
        ]
        return prompts, sessions, rows

    def test_the_same_seed_gives_the_same_prompts_and_sessions_start_with_their_first(self):
        prompts, _, rows = self.fixture()
        one = oc.sample_prompts(prompts, rows, 3, 519, 2, 2)
        two = oc.sample_prompts(prompts, rows, 3, 519, 2, 2)
        self.assertEqual([p["id"] for p in one["prompts"]], [p["id"] for p in two["prompts"]])
        self.assertEqual(one["prompts"], two["prompts"])
        for prompt in one["prompts"]:
            if prompt["is_first"]:
                self.assertEqual(prompt["created_at"][:10],
                                 min(p["created_at"][:10] for p in one["prompts"]
                                     if p["session_id"] == prompt["session_id"]))

    def test_a_session_is_sampled_when_its_project_had_a_memory_before_its_first_prompt(self):
        prompts, _, rows = self.fixture()
        picked = oc.sample_prompts(prompts, rows, 10, 1, 3, 5)
        self.assertNotIn("g1", {prompt["session_id"] for prompt in picked["prompts"]})
        self.assertIn("a3", {prompt["session_id"] for prompt in picked["prompts"]})
        self.assertEqual(
            [o for o in rows if o["session_id"] == "a3" and o["created_at"] < "2026-01-03 10:00:00"],
            [],
            "a3's own session saved nothing before its first prompt; alpha did, and that is the rule",
        )
        small = oc.sample_prompts(prompts, rows, 2, 7, 2, 1)
        self.assertEqual(small["projects"], ["alpha", "beta"])
        self.assertEqual(len(small["prompts"]), 2)


class Reading(unittest.TestCase):
    def test_read_rows_resolves_the_superseded_ids_it_will_filter_by(self):
        with tempfile.TemporaryDirectory() as directory:
            path = pathlib.Path(directory) / "fixture.db"
            connection = sqlite3.connect(path)
            connection.executescript("""
                CREATE TABLE prompts (id INTEGER PRIMARY KEY, session_id TEXT, project TEXT,
                                      content TEXT, created_at TEXT);
                CREATE TABLE sessions (id TEXT PRIMARY KEY, project TEXT, started_at TEXT);
                CREATE TABLE observations (id INTEGER PRIMARY KEY, sync_id TEXT, session_id TEXT,
                    type TEXT, title TEXT, project TEXT, created_at TEXT, deleted_at TEXT,
                    pinned INTEGER);
                CREATE TABLE memory_relations (id INTEGER PRIMARY KEY, source_id TEXT,
                    target_id TEXT, relation TEXT, judgment_status TEXT,
                    created_at TEXT, updated_at TEXT);
                INSERT INTO observations VALUES
                    (1, 's1', 'one', 'decision', 'One', 'alpha', '2026-01-01 10:00:00', NULL, 0),
                    (2, 's2', 'two', 'decision', 'Two', 'alpha', '2026-01-02 10:00:00', NULL, 0);
                INSERT INTO memory_relations VALUES
                    (1, 's1', 's2', 'supersedes', 'judged', '2026-01-03 10:00:00', '2026-01-03 10:00:00');
            """)
            connection.commit()
            connection.close()
            _, _, rows = oc.read_rows(path)
            by_id = {row["id"]: row for row in rows}
            self.assertEqual(len(by_id[2]["superseded"]), 1)
            self.assertEqual(by_id[1]["superseded"], [])


class Scoring(unittest.TestCase):
    def row(self, target, v1, v2=(20, 21), v3=(30,), v4=(40,), first=False, error=None,
            session_id="s1", prompt_id=1, created_at="2026-01-02 10:00:00", **overrides):
        row = {
            "project": "alpha", "target": target, "search_error": error, "is_first": first,
            "session_id": session_id, "prompt_id": prompt_id, "created_at": created_at,
            "v1": list(v1), "v2": list(v2), "v3": list(v3), "v4": list(v4),
            "v1_whole": 100, "v1_titles_bytes": 50, "also_bytes": 30, "verdict_bytes": 30,
            "directive_bytes": 40, "v2_bytes": 10, "v3_bytes": 20, "v4_bytes": 30, "v4_unknown": False,
            "recency": {str(count): {"ids": list(v2), "bytes": 10} for count in oc.RECENCY},
        }
        row.update(overrides)
        return row

    def test_an_empty_or_failed_search_is_not_a_hit_and_leaves_the_denominator(self):
        summary = oc.summarise([
            self.row(None, []),
            self.row(None, [], error="query too long"),
            self.row(20, (1,)),
        ])
        self.assertEqual(summary["scored"], 1)
        self.assertEqual(summary["empty"], 1)
        self.assertEqual(summary["errors"], 1)
        self.assertEqual(summary["coverage"]["ten"], 1.0)

    def test_the_four_names_are_counted_against_the_target(self):
        summary = oc.summarise([
            self.row(10, (10,), v2=(10,), v3=(), v4=(10,)),
            self.row(20, (1,), v2=(20,), v3=(), v4=()),
            self.row(40, (1,), v2=(), v3=(40,), v4=(40,)),
        ])
        self.assertEqual(summary["targets"], {
            "thirty": 1, "ten": 2, "pinned_last_session": 1, "first_prompt": 2,
        })
        self.assertEqual(summary["coverage"]["first_prompt"], 2 / 3)
        sizes = oc.summarise([self.row(1, (1,)), self.row(None, ())])
        self.assertEqual(sizes["bytes"]["thirty_whole"], 100.0)
        self.assertEqual(sizes["bytes"]["thirty_also"], 30.0)

    def test_opening_cost_paid_once(self):
        rows = [
            self.row(10, (1,), v1_whole=1000, v1_titles_bytes=300, v2_bytes=150,
                     first=True, session_id="long", prompt_id=1, created_at="2026-01-01 10:00:00"),
            self.row(20, (1,), v1_whole=1000, v1_titles_bytes=300, v2_bytes=150,
                     session_id="long", prompt_id=2, created_at="2026-01-01 11:00:00"),
            self.row(30, (1,), v1_whole=1000, v1_titles_bytes=300, v2_bytes=150,
                     session_id="long", prompt_id=3, created_at="2026-01-01 12:00:00"),
            self.row(40, (1,), v1_whole=200, v1_titles_bytes=100, v2_bytes=50,
                     first=True, session_id="short", prompt_id=4, created_at="2026-01-02 10:00:00"),
        ]
        summary = oc.summarise(rows)
        self.assertEqual(summary["bytes"]["thirty_titles"], 250.0,
                         "the existing per-prompt mean still weights the long session three times")
        self.assertEqual(summary["bytes"]["thirty_whole"], 800.0)
        sv = summary["session_view"]
        self.assertEqual((sv["sessions"], sv["single_prompt_sessions"], sv["later"]), (2, 1, 2))
        self.assertEqual(sv["bytes"]["thirty_titles"], 200.0,
                         "each session's opening titles are charged once")
        self.assertEqual(sv["bytes"]["thirty_whole"], 600.0,
                         "whole block bytes are per session and kept apart from title bytes")
        self.assertEqual(sv["bytes"]["ten"], 100.0)

    def test_a_later_memory_does_not_earn_a_hit_for_a_frozen_opening(self):
        rows = [
            self.row(7, (1,), v2=(2,), v3=(), v4=(4,), first=True, session_id="s1",
                     prompt_id=1, created_at="2026-01-01 10:00:00"),
            self.row(8, (8,), v2=(8,), v3=(), v4=(4,), session_id="s1",
                     prompt_id=2, created_at="2026-01-01 11:00:00"),
        ]
        summary = oc.summarise(rows)
        self.assertEqual(summary["nonfirst"]["thirty"], 1)
        self.assertEqual(summary["nonfirst"]["ten"], 1)
        sv = summary["session_view"]
        self.assertEqual(sv["targets"]["thirty"], 0)
        self.assertEqual(sv["targets"]["ten"], 0)
        self.assertEqual(sv["pairs"]["ten"]["gained"], 0)

    def test_paired_counts_show_a_loss_and_a_gain_with_equal_coverage(self):
        rows = [
            self.row(99, (1,), v2=(2,), v3=(), v4=(2,), first=True, session_id="s1",
                     prompt_id=1, created_at="2026-01-01 10:00:00"),
            self.row(1, (1,), v2=(2,), v3=(), v4=(2,), session_id="s1",
                     prompt_id=2, created_at="2026-01-01 11:00:00"),
            self.row(2, (1,), v2=(2,), v3=(), v4=(2,), session_id="s1",
                     prompt_id=3, created_at="2026-01-01 12:00:00"),
            self.row(3, (1,), v2=(2,), v3=(), v4=(2,), session_id="s1",
                     prompt_id=4, created_at="2026-01-01 13:00:00"),
        ]
        sv = oc.summarise(rows)["session_view"]
        self.assertEqual(sv["coverage"]["thirty"], 1 / 3)
        self.assertEqual(sv["coverage"]["ten"], 1 / 3)
        self.assertEqual(sv["coverage"]["first_prompt"], 1 / 3)
        for name in ("thirty", "ten", "first_prompt"):
            self.assertEqual(sv["targets"][name], 1)
        for name in ("ten", "first_prompt"):
            self.assertEqual(
                {key: sv["pairs"][name][key] for key in ("rows", "retained", "lost", "gained", "missed")},
                {"rows": 3, "retained": 0, "lost": 1, "gained": 1, "missed": 1},
            )

    def test_unknown_and_empty_denominators_are_reported_explicitly(self):
        rows = [
            self.row(99, (1,), v4=(1,), first=True, session_id="a1", prompt_id=1,
                     created_at="2026-01-01 10:00:00"),
            self.row(None, (1,), v4=(1,), session_id="a1", prompt_id=2, created_at="2026-01-01 11:00:00"),
            self.row(5, (1,), v4=(1,), error="query too long", session_id="a1",
                     prompt_id=3, created_at="2026-01-01 12:00:00"),
            self.row(1, (1,), v4=(1,), session_id="a1", prompt_id=4, created_at="2026-01-01 13:00:00"),
            self.row(99, (1,), v4=(), v4_unknown=True, first=True, session_id="b1",
                     prompt_id=5, created_at="2026-01-02 10:00:00"),
            self.row(2, (1,), v4=(), v4_unknown=True, session_id="b1",
                     prompt_id=6, created_at="2026-01-02 11:00:00"),
        ]
        sv = oc.summarise(rows)["session_view"]
        self.assertEqual((sv["later"], sv["scored"], sv["empty"], sv["errors"]), (4, 2, 1, 1))
        self.assertEqual((sv["first_prompt_known"], sv["first_prompt_unknown"]), (1, 1))
        self.assertEqual((sv["first_prompt_known_sessions"], sv["first_prompt_unknown_sessions"]), (1, 1))
        self.assertEqual(sv["denominators"]["thirty"], 2)
        self.assertEqual(sv["denominators"]["first_prompt"], 1)
        self.assertEqual((sv["targets"]["thirty"], sv["coverage"]["thirty"]), (1, 0.5))
        self.assertEqual((sv["targets"]["first_prompt"], sv["coverage"]["first_prompt"]), (1, 1.0))
        self.assertEqual(sv["bytes"]["first_prompt"], 30.0)
        empty = oc.summarise([
            self.row(99, (1,), first=True, session_id="c1", prompt_id=7, created_at="2026-01-03 10:00:00")
        ])["session_view"]
        self.assertEqual((empty["single_prompt_sessions"], empty["later"], empty["scored"]), (1, 0, 0))
        self.assertIsNone(empty["coverage"]["thirty"])
        self.assertIsNone(empty["coverage"]["first_prompt"])
        self.assertEqual(empty["pairs"]["ten"]["rows"], 0)
        self.assertEqual(empty["bytes"]["thirty_titles"], 50.0)

    def test_print_report_keeps_prompt_output_and_adds_paired_project_cohorts(self):
        rows = [
            self.row(1, (1,), v2=(2,), v4=(2,), first=True, session_id="a1", prompt_id=1,
                     created_at="2026-01-01 10:00:00", project="alpha"),
            self.row(2, (1,), v2=(2,), v4=(2,), session_id="a1", prompt_id=2,
                     created_at="2026-01-01 11:00:00", project="alpha"),
            self.row(9, (9,), v2=(9,), v4=(9,), first=True, session_id="b1", prompt_id=3,
                     created_at="2026-01-02 10:00:00", project="beta"),
        ]
        overall = oc.summarise(rows)
        report = {
            "prompts": len(rows), "sessions": overall["session_view"]["sessions"],
            "projects": ["alpha", "beta"], "seed": 519,
            "search": {}, "current": {},
            "overall": overall, "by_project": oc.per_project(rows),
        }
        buf = io.StringIO()
        with mock.patch.object(oc.search_config, "describe", lambda search: "test search"), \
                contextlib.redirect_stdout(buf):
            oc.print_report(report)
        text = buf.getvalue()
        self.assertIn("Coverage and bytes per prompt:", text)
        self.assertIn("Prompt-time fragment means:", text)
        tail = text.split("Session-paired view", 1)
        self.assertEqual(len(tail), 2)
        paired = tail[1]
        self.assertIn("Paired counts against the observed opening", paired)
        self.assertIn("Title bytes per session, charged once", paired)
        for cohort in ("overall", "alpha", "beta"):
            self.assertIn(f"  {cohort:<24}", paired)
        self.assertIn("— means a zero denominator", paired)


class Invariants(unittest.TestCase):
    def test_the_newest_ten_is_one_list_and_a_mismatch_prints_nothing(self):
        prompts = [{"id": 1, "session_id": "s1", "project": "alpha", "content": "first",
                    "created_at": "2026-01-02 10:00:00", "is_first": True}]
        rows_of_memories = [
            observation(oid, created_at=f"2026-01-01 10:{oid:02d}:00") for oid in range(12)
        ]
        rows = oc.measure(
            {"projects": ["alpha"], "prompts": prompts}, {}, rows_of_memories,
            lambda prompt: block(also=()), lambda prompt, limit: {"results": [], "error": None},
        )
        self.assertEqual(len(rows[0]["v2"]), 10)
        self.assertEqual(rows[0]["v2"], rows[0]["recency"]["10"]["ids"])
        oc.check_invariants(rows)
        wrong_ids = [dict(rows[0])]
        wrong_ids[0]["v2"] = wrong_ids[0]["v2"][:9]
        with self.assertRaises(SystemExit):
            oc.check_invariants(wrong_ids)
        wrong_bytes = [dict(rows[0])]
        wrong_bytes[0]["v2_bytes"] += 1
        with self.assertRaises(SystemExit):
            oc.check_invariants(wrong_bytes)
        unmeasured = [dict(rows[0])]
        unmeasured[0]["v4_unknown"] = True
        unmeasured[0]["v4"] = [1]
        with self.assertRaises(SystemExit):
            oc.check_invariants(unmeasured)


class Wiring(unittest.TestCase):
    def sample(self):
        return {
            "projects": ["alpha"],
            "prompts": [
                {"id": 1, "session_id": "s1", "project": "alpha", "content": "first",
                 "created_at": "2026-01-02 10:00:00", "is_first": True},
                {"id": 2, "session_id": "s1", "project": "alpha", "content": "second",
                 "created_at": "2026-01-02 11:00:00", "is_first": False},
            ],
        }

    def test_the_first_prompt_s_choices_come_from_its_own_cut_and_reach_every_prompt(self):
        calls = []

        def search(prompt, limit):
            calls.append((prompt["id"], limit))
            if limit == 1:
                return {"results": [{"id": 7 if prompt["id"] == 1 else 8, "kind": "decision",
                                     "title": "hit"}], "error": None}
            return {"results": [{"id": 20, "kind": "decision", "title": "chosen"}], "error": None}

        rows = oc.measure(self.sample(), {}, [], lambda prompt: block(also=(7,)), search)
        self.assertIn((1, oc.FIRST_PROMPT_LIMIT), calls)
        self.assertTrue(all(row["v4"] == [20] for row in rows))
        self.assertEqual(rows[0]["v4_bytes"], oc.bytes_of("- #20 [decision] chosen\n"))
        self.assertEqual([row["target"] for row in rows], [8, 7])
        self.assertEqual([row["prompt_id"] for row in rows], [2, 1], "newest first, then the first prompt")

    def test_a_failed_first_prompt_search_makes_the_later_prompt_unknown(self):
        def search(prompt, limit):
            if limit == oc.FIRST_PROMPT_LIMIT:
                return {"results": [], "error": "query too long"}
            return {"results": [{"id": 7, "kind": "decision", "title": "hit"}], "error": None}

        rows = oc.measure(self.sample(), {}, [], lambda prompt: block(also=(7,)), search)
        by_id = {row["prompt_id"]: row for row in rows}
        self.assertTrue(by_id[2]["v4_unknown"])
        self.assertEqual(by_id[2]["v4"], [])
        self.assertEqual(by_id[2]["v4_bytes"], 0)
        summary = oc.summarise(rows)
        self.assertEqual(summary["first_prompt_unknown"], 2)
        self.assertEqual(summary["first_prompt_known"], 0)
        self.assertIsNone(summary["coverage"]["first_prompt"])
        self.assertEqual(summary["bytes"]["first_prompt"], 0.0)

    def test_measure_freezes_session_choices_at_its_first_prompt(self):
        sample = {
            "projects": ["alpha"],
            "prompts": [
                {"id": 1, "session_id": "s1", "project": "alpha", "content": "first",
                 "created_at": "2026-01-02 10:00:00", "is_first": True},
                {"id": 2, "session_id": "s1", "project": "alpha", "content": "second",
                 "created_at": "2026-01-02 11:00:00", "is_first": False},
            ],
        }
        observations = [
            observation(7, created_at="2026-01-01 10:00:00"),
            observation(8, created_at="2026-01-02 10:30:00"),
        ]

        def block_of(prompt):
            return block(also=(7,)) if prompt["id"] == 1 else block(also=(7, 8))

        def target_of(prompt, limit):
            if limit == oc.FIRST_PROMPT_LIMIT:
                return {"results": [{"id": 7, "kind": "decision", "title": "hit"}], "error": None}
            found = 7 if prompt["id"] == 1 else 8
            return {"results": [{"id": found, "kind": "decision", "title": "hit"}], "error": None}

        rows = oc.measure(sample, {}, observations, block_of, target_of)
        by_id = {row["prompt_id"]: row for row in rows}
        self.assertEqual(by_id[2]["v1"], [7, 8], "the prompt-time list sees the later block")
        self.assertEqual(by_id[2]["frozen"]["thirty"], [7])
        self.assertEqual(by_id[2]["frozen"]["ten"], [7])
        self.assertEqual(by_id[2]["frozen"]["first_prompt"], [7])
        summary = oc.summarise(rows)
        self.assertEqual(summary["nonfirst"]["thirty"], 1)
        self.assertEqual(summary["nonfirst"]["ten"], 1)
        sv = summary["session_view"]
        self.assertEqual((sv["targets"]["thirty"], sv["targets"]["ten"], sv["targets"]["first_prompt"]),
                         (0, 0, 0))

    def test_the_first_prompt_byte_mean_excludes_unknown_sessions(self):
        sample = {
            "projects": ["alpha"],
            "prompts": [
                {"id": 1, "session_id": "s1", "project": "alpha", "content": "first",
                 "created_at": "2026-01-02 10:00:00", "is_first": True},
                {"id": 2, "session_id": "s1", "project": "alpha", "content": "second",
                 "created_at": "2026-01-02 11:00:00", "is_first": False},
                {"id": 3, "session_id": "s2", "project": "alpha", "content": "third",
                 "created_at": "2026-01-03 10:00:00", "is_first": True},
            ],
        }

        def search(prompt, limit):
            if limit == oc.FIRST_PROMPT_LIMIT:
                if prompt["session_id"] == "s1":
                    return {"results": [], "error": "query too long"}
                return {"results": [{"id": 20, "kind": "decision", "title": "chosen"}], "error": None}
            return {"results": [{"id": 7, "kind": "decision", "title": "hit"}], "error": None}

        rows = oc.measure(sample, {}, [], lambda prompt: block(also=(7,)), search)
        summary = oc.summarise(rows)
        self.assertEqual(summary["first_prompt_known"], 1)
        self.assertEqual(summary["first_prompt_unknown"], 2)
        self.assertEqual(summary["bytes"]["first_prompt"], oc.bytes_of("- #20 [decision] chosen\n"))


if __name__ == "__main__":
    unittest.main()
