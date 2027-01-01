"""Checks for incomplete or interleaved libtest evidence."""
import contextlib
import importlib.util
import io
from pathlib import Path
import tempfile
import unittest
from unittest import mock


SPEC = importlib.util.spec_from_file_location(
    "compare_test_runs", Path(__file__).parents[1] / "compare-test-runs.py"
)
COMPARATOR = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(COMPARATOR)


class TestOutcomeEvidence(unittest.TestCase):
    def outcomes(self, text):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "tests.log"
            path.write_text(text)
            return COMPARATOR.outcomes(path)

    def test_duplicate_names_and_ignored_tests_remain_counted(self):
        result = self.outcomes(
            "test shared_name ... ok\n"
            "test skipped ... ignored, requires display\n"
            "test result: ok. 1 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out;\n"
            "test shared_name ... ok\n"
            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;\n"
        )
        self.assertEqual(result[("shared_name", "ok")], 2)
        self.assertEqual(result[("skipped", "ignored")], 1)

    def test_native_stderr_splitting_a_test_line_is_incomplete(self):
        with self.assertRaisesRegex(ValueError, "summary totals"):
            self.outcomes(
                "test complete ... ok\n"
                "test player::tests::av1_decoder_opens ... Overrun in OBU bit buffer\n"
                "ok\n"
                "test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;\n"
            )

    def test_missing_and_failed_summaries_are_rejected(self):
        for summary in ("", "test result: FAILED. 1 passed; 1 failed; 0 ignored;\n"):
            with self.subTest(summary=summary), self.assertRaisesRegex(ValueError, "summaries"):
                self.outcomes("test complete ... ok\n" + summary)

    def test_omitted_ignored_test_is_incomplete(self):
        with self.assertRaisesRegex(ValueError, "summary totals"):
            self.outcomes(
                "test complete ... ok\n"
                "test result: ok. 1 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out;\n"
            )

    def compare(self, off, on, *options):
        """The output of the script for two runs of passed tests, or its error."""
        with tempfile.TemporaryDirectory() as directory:
            paths = [str(Path(directory) / name) for name in ("off.log", "on.log")]
            for path, names in zip(paths, (off, on)):
                lines = [f"test {name} ... ok" for name in names]
                Path(path).write_text("\n".join(lines + [f"test result: ok. {len(names)} passed; 0 failed; 0 ignored;", ""]))
            output = io.StringIO()
            with mock.patch.object(COMPARATOR.sys, "argv", ["compare", *options, *paths]), contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
                try:
                    COMPARATOR.main()
                except ValueError as error:
                    return f"error: {error}"
            return output.getvalue()

    def test_tests_of_the_interpreter_runs_feature_may_be_missing_from_the_other(self):
        own = "heap::quarantine::tests::references_to_a_freed_object_are_reported"
        result = self.compare(["shared", own], ["shared"])
        self.assertIn("Identical outcomes: 1 passed", result)
        self.assertIn("Interpreter only, by its feature: 1 passed", result)
        self.assertIn("Identical outcomes: 2 passed", self.compare(["shared", own], ["shared", own]))

    def test_the_tests_of_the_feature_can_be_required(self):
        option = "--expect-interpreter-only"
        own = "heap::quarantine::tests::references_to_a_freed_object_are_reported"
        self.assertIn("its feature: 1 passed", self.compare(["shared", own], ["shared"], option))
        self.assertIn("built with its feature?", self.compare(["shared"], ["shared"], option))
        self.assertIn("Identical outcomes: 1 passed", self.compare(["shared"], ["shared"]))

    def test_any_other_difference_is_an_error(self):
        own = "heap::quarantine::tests::references_to_a_freed_object_are_reported"
        for off, on in ((["shared", "heap::tests::other"], ["shared"]), (["shared"], ["shared", "other"]), (["shared"], ["shared", own]), ([own], ["shared"])):
            with self.subTest(off=off, on=on):
                self.assertEqual(self.compare(off, on), "error: executed test outcomes differ")


if __name__ == "__main__":
    unittest.main()
