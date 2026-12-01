"""Self-checks for search_config.py: what it reads, and which hint it calls a caveat.

    python3 -m unittest discover -s tools/memory-bench -p 'test_*.py'

The constants are read from `src/mcp/output.rs` at run time, so these tests are
the one place that notices when a hint is renamed or its wording moved out of
reach of the reader. Each caveat constant is fed to the classifier as the
sentence the binary would write, and each completeness constant the same way.
"""

import tempfile
import unittest
from pathlib import Path

import search_config as sc


class Classification(unittest.TestCase):
    def test_every_caveat_constant_is_found_and_counted_as_a_caveat(self):
        for name in sc.CAVEATS:
            with self.subTest(constant=name):
                said = " ".join(sc.literal(name).split())
                self.assertTrue(said, f"`{name}` reads as an empty sentence")
                self.assertIs(sc.caveat({"hint": said}, "leteo"), True)

    def test_the_completeness_constants_are_found_and_are_not_caveats(self):
        for name in sc.COMPLETENESS:
            with self.subTest(constant=name):
                said = " ".join(sc.literal(name).split())
                self.assertTrue(said, f"`{name}` reads as an empty sentence")
                self.assertIs(sc.caveat({"hint": said}, "leteo"), False)

    def test_a_caveat_passed_through_a_formatter_is_still_a_caveat(self):
        # `corrected_terms_hint` builds its sentence around the terms it read,
        # and the reply carries the built one, never the format string.
        format_string = sc.literal("corrected_terms_hint")
        said = format_string.replace("{substitutions}", '"idnetifier" for "identifier"')
        self.assertIs(sc.caveat({"hint": said}, "leteo"), True)

    def test_a_clamped_page_is_not_a_caveat_at_its_formatted_length(self):
        format_string = sc.literal("clamped_hint")
        self.assertIs(sc.caveat({"hint": format_string.replace("{cap}", "20")}, "leteo"), False)

    def test_a_reply_with_no_hint_is_confident(self):
        self.assertIs(sc.caveat({}, "leteo"), False)

    def test_an_engine_without_the_field_is_not_measured_rather_than_confident(self):
        # Engram's replies carry no `hint` at all; `False` here counted every one
        # of its answers as a confident one.
        self.assertIsNone(sc.caveat({"hint": "anything at all"}, "engram"))
        self.assertIsNone(sc.caveat({}, "engram"))


class Rows(unittest.TestCase):
    def shipped(self):
        return {"semantic_search": True, "language": "en", "language_detected": True,
                "model": "/opt/leteo/model", "vectors": {"covered": 91, "total": 91}}

    def test_the_shipped_search_has_nothing_to_report(self):
        self.assertEqual(sc.deviations(self.shipped()), [])

    def test_a_semantic_run_names_the_mode_and_the_language(self):
        rows = sc.rows(self.shipped())
        self.assertEqual(rows["search mode"], "semantic")
        self.assertEqual(rows["memory language"], "en (detected per memory)")
        self.assertEqual(rows["semantic model"], "/opt/leteo/model")
        self.assertEqual(rows["vectors"], "91 of 91 memories the stage can reach")

    def test_a_model_inside_the_repository_is_named_relative_to_it(self):
        inside = dict(self.shipped(), model=str(sc.ROOT / "assets" / "model"))
        self.assertEqual(sc.rows(inside)["semantic model"], "assets/model")
        outside = dict(self.shipped(), model="/opt/leteo/model")
        self.assertEqual(sc.rows(outside)["semantic model"], "/opt/leteo/model")

    def test_a_stage_with_no_model_is_lexical_whatever_the_setting_says(self):
        search = dict(self.shipped(), model=None)
        self.assertEqual(sc.rows(search)["search mode"], "lexical (no model installed)")
        self.assertIn("no verified model was found", sc.deviations(search)[0])

    def test_the_setting_turned_off_says_so(self):
        search = dict(self.shipped(), semantic_search=False)
        self.assertEqual(sc.rows(search)["search mode"], "lexical (semantic_search off)")
        self.assertTrue(any("semantic_search" in line for line in sc.deviations(search)))

    def test_a_language_set_by_hand_is_a_deviation(self):
        search = dict(self.shipped(), language="es", language_detected=False)
        self.assertEqual(sc.rows(search)["memory language"], "es (set)")
        self.assertTrue(any("es" in line for line in sc.deviations(search)))

    def test_missing_vectors_are_recorded_and_never_refused(self):
        # The backfill fills them in the background after the store is written,
        # so refusing on a number that changes while it runs would accept one
        # run and refuse the next for the same input.
        search = dict(self.shipped(), vectors={"covered": 40, "total": 91})
        self.assertEqual(sc.rows(search)["vectors"], "40 of 91 memories the stage can reach")
        self.assertEqual(sc.deviations(search), [])

    def test_an_unreadable_coverage_is_not_a_zero(self):
        search = dict(self.shipped(), vectors=None)
        self.assertEqual(sc.rows(search)["vectors"], "not counted")
        self.assertEqual(sc.deviations(search), [])


class Refusal(unittest.TestCase):
    """`require_shipped` stops the run, so it is asked with the flag set."""

    def test_the_flag_lets_a_deliberate_difference_run(self):
        search = {"semantic_search": False, "language": "es", "language_detected": False,
                  "model": None, "vectors": None}
        self.assertTrue(sc.deviations(search))
        self.assertIsNone(sc.require_shipped(search, True, "a test"))

    def test_an_undeclared_difference_stops_the_run(self):
        search = {"semantic_search": False, "language": "es", "language_detected": False,
                  "model": None, "vectors": None}
        with self.assertRaises(SystemExit) as caught:
            sc.require_shipped(search, False, "a test")
        self.assertNotEqual(caught.exception.code, 0)
        self.assertIn("a test", str(caught.exception.code))
        self.assertIn("semantic_search", str(caught.exception.code))

    def test_a_store_that_cannot_be_read_is_an_error_and_not_an_empty_search(self):
        with self.assertRaises(sc.CannotRead) as caught:
            sc.read("/nonexistent/leteo", "/nonexistent/leteo.db")
        self.assertIn("could not start", str(caught.exception))

    def test_a_report_without_the_search_object_is_an_error(self):
        # A binary older than this change answers the exit code and the JSON
        # and still says nothing about the search; reading it as a shipped
        # configuration is how a table gets published under a search nobody
        # measured.
        with tempfile.TemporaryDirectory() as where:
            stub = Path(where) / "old-leteo"
            stub.write_text("#!/bin/sh\nprintf '{\"healthy\": true}\\n'\n")
            stub.chmod(0o755)
            with self.assertRaises(sc.CannotRead) as caught:
                sc.read(stub, "/nonexistent/leteo.db")
        self.assertIn("no `search` object", str(caught.exception))


if __name__ == "__main__":
    unittest.main()
