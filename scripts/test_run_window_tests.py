#!/usr/bin/env python3
"""scripts/run-window-tests.py against made-up tests: no app, no window."""
import contextlib
import importlib.util
import io
import os
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

SPEC = importlib.util.spec_from_file_location("run_window_tests", Path(__file__).with_name("run-window-tests.py"))
runner = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(runner)


class Runner(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.folder = Path(temporary.name)
        (self.folder / "app").write_text("")
        no_picture = mock.patch.object(runner, "picture_of_the_screen")
        no_picture.start()
        self.addCleanup(no_picture.stop)

    def run_tests(self, seconds=20, grace=5, needs="", **scripts):
        for name, code in scripts.items():
            (self.folder / f"{name}.py").write_text(code)
        (self.folder / "list").write_text("# a comment\n\n" + "".join(f"{name}.py {needs}\n" for name in scripts))
        said = io.StringIO()
        with contextlib.redirect_stdout(said):
            status = runner.main([str(self.folder / "app"), "--list", str(self.folder / "list"), "--folder", str(self.folder),
                                  "--out", str(self.folder / "out"), "--seconds", str(seconds), "--grace", str(grace)])
        return status, said.getvalue()

    GOOD = "print('PASS a: x'); print('PASS b: y'); print('2 passed, 0 failed')"

    def test_passes_and_leaves_nothing(self):
        status, said = self.run_tests(good=self.GOOD)
        self.assertEqual(status, 0)
        self.assertIn("good.py: 2 passed, 0 failed", said)
        self.assertIn("1 of 1 tests passed", said)
        self.assertFalse((self.folder / "out" / "good").exists())

    def test_a_failed_check_fails_though_the_test_exits_zero(self):
        status, said = self.run_tests(bad="print('PASS a: x'); print('FAIL b: y'); print('1 passed, 1 failed')", good=self.GOOD)
        self.assertEqual(status, 1)
        self.assertIn("bad.py: 1 passed, 1 failed", said)
        self.assertIn("good.py: 2 passed, 0 failed", said)
        self.assertTrue((self.folder / "out" / "bad" / "output.txt").is_file())

    def test_an_error_fails(self):
        self.assertEqual(self.run_tests(bad=self.GOOD + "; raise SystemExit('no')")[0], 1)

    def test_a_test_without_checks_fails(self):
        self.assertEqual(self.run_tests(bad="print('0 passed, 0 failed')")[0], 1)
        self.assertEqual(self.run_tests(bad="print('PASS a: x')")[0], 1)

    def test_a_missing_image_fails_and_is_named(self):
        status, said = self.run_tests(needs="no.img", bad=self.GOOD)
        self.assertEqual(status, 1)
        self.assertIn("missing: no.img", said)

    def test_an_empty_list_and_a_missing_app_fail(self):
        with self.assertRaises(SystemExit):
            self.run_tests()
        (self.folder / "app").unlink()
        with self.assertRaises(SystemExit):
            self.run_tests(good=self.GOOD)

    def test_a_test_out_of_time_is_stopped_with_what_it_started(self):
        # The test ignores SIGINT, and its child would live for a minute.
        code = ("import signal, subprocess, sys, time\nsignal.signal(signal.SIGINT, signal.SIG_IGN)\n"
                "child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)'])\n"
                "print('child', child.pid, flush=True)\ntime.sleep(60)\n")
        status, said = self.run_tests(seconds=2, grace=1, late=code)
        self.assertEqual(status, 1)
        self.assertIn("ran out of time", said)
        child = int(next(line for line in said.splitlines() if line.startswith("child")).split()[1])
        for _ in range(50):
            try:
                os.kill(child, 0)
            except ProcessLookupError:
                return
            # Killed, and waiting for init to collect it.
            stat = Path(f"/proc/{child}/stat")
            if stat.exists() and stat.read_text().rsplit(")", 1)[1].split()[0] == "Z":
                return
            time.sleep(0.1)
        self.fail("the child is still running")

    def test_ci_lists_tests_that_exist(self):
        for test, _images in runner.read_list(runner.WINDOW / "ci-tests.txt"):
            self.assertTrue((runner.WINDOW / test).is_file(), test)


if __name__ == "__main__":
    unittest.main()
