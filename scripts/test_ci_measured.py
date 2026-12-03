"""scripts/ci-measured.py keeps the command's status and never invents a number."""
import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest

SCRIPT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "ci-measured.py")
spec = importlib.util.spec_from_file_location("ci_measured", SCRIPT)
measured = importlib.util.module_from_spec(spec)
spec.loader.exec_module(measured)


def run(*command):
    return subprocess.run([sys.executable, SCRIPT, *command], capture_output=True, text=True)


class Measured(unittest.TestCase):
    def test_the_status_is_the_commands_own(self):
        for code in (0, 7, 101):
            done = run("sh", "-c", f"echo out; exit {code}")
            self.assertEqual(done.returncode, code)
            self.assertIn("out\n", done.stdout)
            self.assertIn("measured: largest program", done.stdout)
        self.assertEqual(run("sh", "-c", "kill -9 $$").returncode, 137)

    def test_a_number_that_is_not_there_is_unknown(self):
        self.assertIsNone(measured.peak("/nowhere"))
        self.assertIsNone(measured.disk("/nowhere"))
        self.assertEqual(measured.mib(None), "unknown")

    def test_only_real_disks_count(self):
        with tempfile.TemporaryDirectory() as folder:
            os.makedirs(f"{folder}/block/259:0/device")
            os.makedirs(f"{folder}/block/253:1")
            with open(f"{folder}/io.stat", "w") as file:
                file.write("259:0 rbytes=10 wbytes=20 rios=1\n253:1 rbytes=99 wbytes=99\n254:0\n")
            self.assertEqual(measured.disk(folder, f"{folder}/block"), (10, 20))


if __name__ == "__main__":
    unittest.main()
