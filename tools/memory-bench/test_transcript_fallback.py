"""Self-checks for transcript_fallback.py: the deterministic half only.

    cd tools/memory-bench && python3 -m unittest test_transcript_fallback

Fixtures only. Nothing here opens a store, reads `~/.claude`, or starts the
Leteo binary: the experiment itself is measured against copies by the script,
and a scheduled test against the user's own data is what AGENTS.md rule 1
forbids. The version tests start this Python interpreter, not a Leteo server.
"""

import json
import pathlib
import re
import sys
import tempfile
import unittest

import transcript_fallback as tf

SOURCE = pathlib.Path(tf.__file__).resolve().parents[2] / "src" / "memory" / "normalize.rs"


def record(kind="user", content=None, **extra):
    row = {"type": kind, "sessionId": "s-1", "timestamp": "2026-01-01T00:00:00Z"}
    if content is not None:
        row["message"] = {"role": kind, "content": content}
    row.update(extra)
    return row


class MessageText(unittest.TestCase):
    def test_a_string_content_is_the_text(self):
        self.assertEqual(tf.message_text(record(content="hello there")), "hello there")

    def test_a_block_list_keeps_text_and_drops_tool_traffic(self):
        content = [
            {"type": "text", "text": "the prose"},
            {"type": "tool_use", "id": "t1", "name": "bash", "input": {"command": "rm -rf /"}},
            {"type": "tool_result", "tool_use_id": "t1", "content": "output nobody asked about"},
            {"type": "thinking", "thinking": "internal monologue"},
            {"type": "text", "text": "and the rest"},
        ]
        self.assertEqual(tf.message_text(record(content=content)), "the prose\nand the rest")

    def test_a_non_message_record_carries_no_text(self):
        self.assertIsNone(tf.message_text({"type": "mode", "sessionId": "s-1"}))
        self.assertIsNone(tf.message_text({"type": "summary", "summary": "a summary"}))

    def test_a_message_without_a_message_object_or_text_is_none(self):
        self.assertIsNone(tf.message_text({"type": "user"}))
        self.assertIsNone(tf.message_text(record(content=[{"type": "tool_result", "content": "x"}])))
        self.assertIsNone(tf.message_text(record(content=[{"type": "text", "text": "   "}])))
        self.assertIsNone(tf.message_text(record(content=42)))


class Privacy(unittest.TestCase):
    def test_private_spans_are_redacted_like_the_product(self):
        self.assertEqual(tf.sanitise("before <PRIVATE>secret\nvalue</private> after"), "before [REDACTED] after")

    def test_invisible_and_bidirectional_characters_are_removed(self):
        self.assertEqual(tf.sanitise("a\u200bb\u202ec\ufeffd\U000e0041e"), "abcde")

    def test_a_nul_becomes_a_space_because_fts5_cannot_index_it(self):
        self.assertEqual(tf.sanitise("a\0b"), "a b")

    def test_the_ranges_are_the_ones_the_product_strips(self):
        # A copy of a rule is a second rule unless something holds the two
        # together. `invisible()` is Rust, so the ranges are read back out of it.
        text = SOURCE.read_text(encoding="utf-8")
        start = text.index("fn invisible(character: char) -> bool {")
        body = text[start:text.index("\n}\n", start)]
        pairs = {
            (int(low, 16), int(high, 16))
            for low, high in re.findall(r"'\\u\{([0-9A-Fa-f]+)\}'\s*\.\.=\s*'\\u\{([0-9A-Fa-f]+)\}'", body)
        }
        endpoints = {code for pair in pairs for code in pair}
        singles = {
            (int(code, 16), int(code, 16))
            for code in re.findall(r"'\\u\{([0-9A-Fa-f]+)\}'", body)
            if int(code, 16) not in endpoints
        }
        self.assertTrue(pairs and singles, f"no ranges read out of {SOURCE}")
        self.assertEqual(set(tf.INVISIBLE_RANGES), pairs | singles)


class Scoping(unittest.TestCase):
    def test_a_working_directory_matches_its_project(self):
        self.assertTrue(tf.project_matches("/home/dev/repo/alpha-api", "alpha-api"))
        self.assertTrue(tf.project_matches("/Users/x/alpha-api/src", "alpha-api"))
        self.assertTrue(tf.project_matches("alpha-api", "alpha-api"))

    def test_a_longer_directory_name_is_not_the_project(self):
        self.assertFalse(tf.project_matches("/Users/x/repo/alpha-api-v2", "alpha-api"))
        self.assertFalse(tf.project_matches("/Users/x/repo/beta-web", "alpha-api"))

    def test_the_synthetic_corpus_projects_have_no_directory(self):
        cwds = [
            "/home/dev/repo/another-project",
            "/home/dev/worktree/leteo~issue-736-transcript-fallback",
        ]
        for cwd in cwds:
            for project in ("alpha-api", "beta-web"):
                self.assertFalse(tf.project_matches(cwd, project))


class Weak(unittest.TestCase):
    def test_no_results_is_weak(self):
        self.assertTrue(tf.weak(0, False))
        self.assertTrue(tf.weak(0, None))

    def test_a_reply_that_says_do_not_rely_on_it_is_weak(self):
        self.assertTrue(tf.weak(5, True))

    def test_an_unreadable_caveat_is_weak(self):
        # None means the reply could not be read, which is not evidence that
        # memory had a good answer; the fallback is consulted rather than the
        # question vanishing from the weak set.
        self.assertTrue(tf.weak(5, None))

    def test_results_without_a_caveat_are_not_weak(self):
        self.assertFalse(tf.weak(5, False))


class Query(unittest.TestCase):
    def test_every_word_is_quoted_and_ored(self):
        self.assertEqual(tf.fts_query("how do we rate limit?"), '"how" OR "do" OR "we" OR "rate" OR "limit"')

    def test_fts_operators_in_the_question_are_data(self):
        self.assertEqual(tf.fts_query('a OR b NEAR(c) "d" *'), '"a" OR "OR" OR "b" OR "NEAR" OR "c" OR "d"')

    def test_repeats_are_dropped_case_insensitively(self):
        self.assertEqual(tf.fts_query("Pool pool POOL pgx"), '"Pool" OR "pgx"')

    def test_punctuation_only_asks_nothing(self):
        self.assertIsNone(tf.fts_query("?! ... ---"))

    def test_underscore_is_a_word_character_to_the_tokenizer_and_here(self):
        self.assertEqual(tf.fts_query("es_mig"), '"es_mig"')

    def test_the_term_cap_bounds_a_pasted_paragraph(self):
        self.assertEqual(len(tf.fts_terms(" ".join(f"w{i}" for i in range(100)))), tf.MAX_TERMS)


class Identifying(unittest.TestCase):
    def members(self):
        return [
            dict(key="zustand", title="Use Zustand instead of Redux", content="Zustand stores per domain."),
            dict(key="hydr", title="Hydration mismatch from Date rendering", content="React re-rendered the tree."),
        ]

    def test_the_key_is_the_strict_phrase_and_separators_become_spaces(self):
        found = tf.identifying_phrases(self.members())
        self.assertEqual(found["zustand"]["strict"], ("zustand",))
        self.assertEqual(tf.identifying_phrases([dict(key="es_mig", title="x", content="y")])["es_mig"]["strict"],
                         ("es mig",))

    def test_a_rare_word_is_reported_apart_from_the_key(self):
        found = tf.identifying_phrases(self.members())
        self.assertIn("hydration", found["hydr"]["rare"])
        self.assertNotIn("react", found["hydr"]["rare"])

    def test_a_phrase_is_found_in_a_capped_excerpt(self):
        hits = [dict(excerpt="… the choice of Zustand for client state …")]
        self.assertEqual(tf.phrase_hit(hits, ("zustand",)), "zustand")
        self.assertIsNone(tf.phrase_hit(hits, ("redux",)))

    def test_a_short_key_inside_a_longer_word_is_not_a_hit(self):
        self.assertIsNone(tf.phrase_hit([dict(excerpt="open the csproj file")], ("csp",)))
        self.assertEqual(tf.phrase_hit([dict(excerpt="the CSP header has a nonce")], ("csp",)), "csp")

    def test_the_excerpt_cap_counts_bytes_and_keeps_utf8_whole(self):
        capped = tf.cap_bytes("ñ" * 500, 400)
        self.assertLessEqual(len(capped.encode("utf-8")), 400)
        self.assertTrue(capped.endswith("…"))


class Index(unittest.TestCase):
    """The FTS5 path, over a temp tree of fixture transcripts and never a real one."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.tmp.name) / "transcripts"
        (self.root / "alpha-api").mkdir(parents=True)
        (self.root / "beta-web").mkdir()
        alpha = [
            json.dumps(record(content="the pool exhausted at four hundred rps", sessionId="s-a",
                              cwd="/home/dev/repo/alpha-api")),
            json.dumps(record(kind="assistant",
                              content=[{"type": "text", "text": "one shared pool"},
                                       {"type": "tool_result", "content": "never indexed"}],
                              sessionId="s-a", cwd="/home/dev/repo/alpha-api")),
            "{ not json",
            json.dumps(["not", "a", "record"]),
            json.dumps({"type": "summary", "summary": "ignored"}),
        ]
        (self.root / "alpha-api" / "a.jsonl").write_text("\n".join(alpha), encoding="utf-8")
        beta = [json.dumps(record(content="unrelated billing text", sessionId="s-b",
                                  cwd="/home/dev/repo/beta-web"))]
        (self.root / "beta-web" / "b.jsonl").write_text("\n".join(beta), encoding="utf-8")
        self.db = pathlib.Path(self.tmp.name) / "index.db"
        self.con, self.stats = tf.build_index(self.root, self.db)

    def tearDown(self):
        self.con.close()
        self.tmp.cleanup()

    def test_the_index_counts_only_messages_and_names_skipped_lines(self):
        self.assertEqual(self.stats["transcripts"], 2)
        self.assertEqual(self.stats["transcripts_with_messages"], 2)
        self.assertEqual(self.stats["messages"], 3)
        self.assertEqual(self.stats["sessions"], 2)
        self.assertEqual(self.stats["skipped_lines"], 2)
        self.assertEqual(self.stats["projects"], 2)

    def test_tool_traffic_is_not_searchable(self):
        self.assertEqual(tf.search_transcripts(self.con, "never indexed"), [])

    def test_scoping_returns_only_the_named_working_directory(self):
        hits = tf.search_transcripts(self.con, "pool", ["/home/dev/repo/alpha-api"])
        self.assertTrue(hits)
        self.assertTrue(all(hit["project"] == "alpha-api" for hit in hits))
        self.assertEqual(tf.search_transcripts(self.con, "pool", ["/home/dev/repo/beta-web"]), [])

    def test_an_empty_scope_is_an_empty_answer(self):
        self.assertEqual(tf.search_transcripts(self.con, "pool", []), [])

    def test_only_limits_which_project_directories_are_indexed(self):
        database = pathlib.Path(self.tmp.name) / "only-beta.db"
        con, stats = tf.build_index(self.root, database, only={"beta-web"})
        try:
            self.assertEqual(stats["transcripts"], 1)
            self.assertEqual(stats["messages"], 1)
            self.assertEqual(tf.search_transcripts(con, "pool"), [])
            self.assertTrue(tf.search_transcripts(con, "billing"))
        finally:
            con.close()

    def test_a_record_without_a_session_id_falls_back_to_the_file_stem(self):
        root = pathlib.Path(self.tmp.name) / "solo"
        (root / "alpha-api").mkdir(parents=True)
        line = json.dumps({
            "type": "user",
            "message": {"role": "user", "content": "the fallback session"},
            "cwd": "/home/dev/repo/alpha-api",
            "timestamp": "2026-01-01T00:00:00Z",
        })
        (root / "alpha-api" / "stem.jsonl").write_text(line, encoding="utf-8")
        con, stats = tf.build_index(root, pathlib.Path(self.tmp.name) / "stem.db")
        try:
            self.assertEqual(stats["sessions"], 1)
            self.assertEqual(tf.search_transcripts(con, "fallback session")[0]["session"], "stem")
        finally:
            con.close()

    def test_the_batch_boundary_inserts_every_message_exactly_once(self):
        # A flush that forgets to clear the batch re-inserts the tail; the stats
        # count appends, so only the table's own row count can see it.
        root = pathlib.Path(self.tmp.name) / "many"
        (root / "alpha-api").mkdir(parents=True)
        lines = [
            json.dumps(record(content=f"message {i} about pools", sessionId="s",
                              cwd="/home/dev/repo/alpha-api"))
            for i in range(tf.BATCH_ROWS + 1)
        ]
        (root / "alpha-api" / "many.jsonl").write_text("\n".join(lines), encoding="utf-8")
        con, stats = tf.build_index(root, pathlib.Path(self.tmp.name) / "many.db")
        try:
            self.assertEqual(stats["messages"], tf.BATCH_ROWS + 1)
            self.assertEqual(
                con.execute("SELECT count(*) FROM transcript").fetchone()[0], tf.BATCH_ROWS + 1
            )
        finally:
            con.close()


class Domain(unittest.TestCase):
    """The note and the transferability flag, over the measured inputs."""

    def test_no_matching_directory_is_structurally_zero(self):
        state = tf.domain_state(["alpha-api"], ["/home/dev/repo/leteo"], 1234, 12, 16)
        self.assertTrue(state["structurally_zero"])
        self.assertFalse(state["recall_transfers"])
        self.assertEqual(state["scoped_matched_projects"], [])
        self.assertIn("None of the corpus's projects (alpha-api)", state["note"])
        self.assertIn("1,234 bytes", state["note"])
        self.assertIn("12 of 16", state["note"])

    def test_a_matching_directory_is_measured_but_recall_still_does_not_transfer(self):
        # A directory name matching a corpus project makes the scoped half
        # measurable; it does not make the synthetic questions that project's
        # labelled set, so the flag stays false and the note says why.
        state = tf.domain_state(["alpha-api"], ["/home/dev/repo/alpha-api"], 99, 3, 16)
        self.assertFalse(state["structurally_zero"])
        self.assertFalse(state["recall_transfers"])
        self.assertEqual(state["scoped_matched_projects"], ["/home/dev/repo/alpha-api"])
        self.assertIn("was measured", state["note"])
        self.assertNotIn("zero by construction", state["note"])


class Caveats(unittest.TestCase):
    def test_unreadable_replies_are_counted(self):
        rows = [{"caveat": None}, {"caveat": None}, {"caveat": None}, {"caveat": False}, {"caveat": True}]
        self.assertEqual(tf.unreadable_caveats(rows), 3)


class Version(unittest.TestCase):
    def test_a_working_binary_reports_its_version(self):
        version, error = tf.read_version(sys.executable)
        self.assertTrue(version and version.startswith("Python"))
        self.assertIsNone(error)

    def test_a_missing_binary_is_unreadable_not_empty(self):
        version, error = tf.read_version(pathlib.Path(tempfile.gettempdir()) / "leteo-no-such-binary")
        self.assertIsNone(version)
        self.assertTrue(error)
        self.assertLessEqual(len(error), tf.VERSION_ERROR_BYTES)


class Verdict(unittest.TestCase):
    """The build-or-drop call, which is the deliverable the issue records."""

    def report(self, newly_correct=0, newly_answered=0, answered_any=0,
               structurally_zero=True, recall_transfers=False, version="leteo 0.6.1 (schema 30)"):
        return {
            "binary": {"version": version, "version_error": None if version else "exit 1"},
            "fallback": {"unscoped": {
                "newly_correct": newly_correct,
                "no_answer_newly_answered": newly_answered,
                "no_answer_answered_any_row": answered_any,
                "reply_tokens_mean": 424.7,
            }},
            "index": {"db_bytes": 49_422_336, "text_bytes": 24_246_980},
            "tokens": {"unit": "~tokens (bytes/4)"},
            "domain": {"structurally_zero": structurally_zero, "recall_transfers": recall_transfers},
        }

    def test_an_unanswerable_question_answered_makes_it_a_drop_even_with_a_gain(self):
        # The precedence that matters: three gains do not pay for one false answer.
        verdict = tf.verdict(self.report(newly_correct=3, newly_answered=1, answered_any=12))
        self.assertEqual(verdict["call"], "drop")

    def test_a_pure_false_answer_is_a_drop_that_names_the_precision_loss(self):
        # Zero gains and one false answer must not fall through to the
        # uninformative branch: the call is the same drop, the reason is not.
        verdict = tf.verdict(self.report(newly_correct=0, newly_answered=1, answered_any=1))
        self.assertEqual(verdict["call"], "drop")
        self.assertIn("answers 1 unanswerable", " ".join(verdict["reasons"]))

    def test_nothing_gained_and_nothing_answered_is_an_uninformative_drop(self):
        verdict = tf.verdict(self.report())
        self.assertEqual(verdict["call"], "drop (uninformative)")

    def test_a_gain_without_a_false_answer_is_a_build_candidate(self):
        verdict = tf.verdict(self.report(newly_correct=2, newly_answered=0, structurally_zero=False,
                                          recall_transfers=True))
        self.assertEqual(verdict["call"], "build candidate")

    def test_a_gain_stays_a_build_candidate_when_the_recall_does_not_transfer(self):
        # The shape the script produces when it finds a gain on a record whose
        # corpus and transcripts are different projects: the call stands, the
        # non-transferable reason qualifies it.
        verdict = tf.verdict(self.report(newly_correct=2, newly_answered=0, structurally_zero=False,
                                          recall_transfers=False))
        self.assertEqual(verdict["call"], "build candidate")
        self.assertIn("not transferable", " ".join(verdict["reasons"]))

    def test_an_unmeasured_scoped_half_is_named_only_when_it_is(self):
        absent = " ".join(tf.verdict(self.report(structurally_zero=True))["reasons"])
        present = " ".join(tf.verdict(self.report(structurally_zero=False))["reasons"])
        self.assertIn("structurally zero", absent)
        self.assertNotIn("structurally zero", present)

    def test_a_non_transferable_recall_is_named_only_when_it_is(self):
        absent = " ".join(tf.verdict(self.report(recall_transfers=False))["reasons"])
        present = " ".join(tf.verdict(self.report(recall_transfers=True))["reasons"])
        self.assertIn("not transferable", absent)
        self.assertNotIn("not transferable", present)

    def test_an_unreadable_binary_version_is_named(self):
        reasons = " ".join(tf.verdict(self.report(version=None))["reasons"])
        self.assertIn("not attributable to 0.6.1", reasons)
        readable = " ".join(tf.verdict(self.report(version="leteo 0.6.1 (schema 30)"))["reasons"])
        self.assertNotIn("not attributable to 0.6.1", readable)


if __name__ == "__main__":
    unittest.main()
