#!/usr/bin/env python3
"""Runs the window tests in tests/window/ci-tests.txt one at a time: run-window-tests.py BINARY [--out DIR]

Prints the pass count of each and fails if any test failed, stopped, ran out of time, reached no checks or lacks an
image. Every test runs whatever happened to the one before. A test's own exit status is not enough: one whose checks
failed still exits 0, so its PASS and FAIL lines and its last total are read too. What a test that failed left (its
output, the app's output, a picture of the window and of the screen) stays in DIR; a test that passed leaves nothing.
"""
import argparse
import os
import re
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

WINDOW = Path(__file__).resolve().parent.parent / "tests" / "window"
TOTAL = re.compile(r"^(\d+) passed, (\d+) failed$", re.M)


def read_list(path):
    """[(test, [image...])], one for each line that is not empty or a comment."""
    tests = []
    for line in Path(path).read_text().splitlines():
        words = line.split("#", 1)[0].split()
        if words:
            tests.append((words[0], words[1:]))
    if not tests:
        raise SystemExit(f"{path} lists no test")
    return tests


def judge(output, status):
    """(passed, failed, why not): why is empty only for a test that ran to the end with every check passed."""
    passed = len(re.findall(r"^PASS ", output, re.M))
    failed = len(re.findall(r"^FAIL ", output, re.M))
    totals = TOTAL.findall(output)
    if status != 0:
        return passed, failed, f"exit status {status}"
    if failed or (totals and int(totals[-1][1])):
        return passed, failed, "a check failed"
    if not totals or not passed:
        return passed, failed, "no checks ran to a total"
    return passed, failed, ""


def picture_of_the_screen(path):
    """Shows what the window's own picture cannot, such as a system question in front of it."""
    if shutil.which("screencapture"):
        try:
            subprocess.run(["screencapture", "-x", str(path)], timeout=30, capture_output=True)
        except subprocess.TimeoutExpired:
            pass


def run_one(test, images, binary, folder, out, seconds, grace):
    missing = [name for name in [test, *images] if not (folder / name).is_file()]
    if missing:
        return 0, 0, "missing: " + ", ".join(missing)
    out.mkdir(parents=True)
    log = out / "output.txt"
    late = False
    with open(log, "wb") as written:
        # A session of its own, so an app the test left behind is stopped with it.
        process = subprocess.Popen([sys.executable, "-u", str(folder / test), str(binary)], stdout=written, stderr=subprocess.STDOUT,
                                   stdin=subprocess.DEVNULL, start_new_session=True, env={**os.environ, "SALVAGE_WINDOW_FAILURES": str(out)})
        try:
            process.wait(seconds)
        except subprocess.TimeoutExpired:
            late = True
            picture_of_the_screen(out / "screen.png")
            # To the test alone: it takes the window's picture and stops the app.
            process.send_signal(signal.SIGINT)
            try:
                process.wait(grace)
            except subprocess.TimeoutExpired:
                pass
        finally:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass
            process.wait()
    output = log.read_text(errors="replace")
    print(output, end="", flush=True)
    passed, failed, why = judge(output, process.returncode)
    if late:
        why = f"it ran out of time ({seconds} s)"
    if not why:
        shutil.rmtree(out)
    elif not (out / "screen.png").exists():
        picture_of_the_screen(out / "screen.png")
    return passed, failed, why


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("binary")
    parser.add_argument("--list", default=WINDOW / "ci-tests.txt", type=Path)
    parser.add_argument("--folder", default=WINDOW, type=Path)
    parser.add_argument("--out", default=WINDOW / "failures", type=Path)
    parser.add_argument("--seconds", default=600, type=float, help="how long one test may take")
    parser.add_argument("--grace", default=90, type=float, help="how long a test out of time has to stop by itself")
    options = parser.parse_args(argv)
    if not Path(options.binary).is_file():
        raise SystemExit(f"{options.binary} is not there")
    tests = read_list(options.list)
    shutil.rmtree(options.out, ignore_errors=True)
    lines, bad = [], 0
    for test, images in tests:
        print(f"== {test}", flush=True)
        began = time.monotonic()
        passed, failed, why = run_one(test, images, Path(options.binary).resolve(), options.folder.resolve(),
                                      options.out.resolve() / Path(test).stem, options.seconds, options.grace)
        bad += bool(why)
        lines.append(f"{'FAILED' if why else 'ok':6}  {test}: {passed} passed, {failed} failed, {time.monotonic() - began:.0f} s"
                     + (f" ({why})" if why else ""))
        print(lines[-1], flush=True)
    print("\n".join(["== window tests", *lines, f"{len(tests) - bad} of {len(tests)} tests passed"]), flush=True)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
