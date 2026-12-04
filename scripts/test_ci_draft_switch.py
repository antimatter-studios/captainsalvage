#!/usr/bin/env python3
"""The draft switch: a draft pull request takes no runner, and marking it ready for review starts
its full pipeline (the rollout of rust-fs-ext4#723).

GitHub's default pull_request types are opened, synchronize and reopened, so without
ready_for_review a draft turned ready starts nothing. And GitHub starts a draft's run like any
other, so every job that could take a runner on its own (one with no needs:, or one whose condition
overrides the implicit success() so a skipped dependency does not stop it) must be false for a
draft. The guard is true on every other event, so push and workflow_dispatch runs, and the `ci`
check they report, are unchanged. A workflow that a label starts (windows-oracle) is not started by
ready_for_review, so it needs only the guard. Needs no network and nothing outside the standard
library: the workflows are read as text, one job at a time."""
import re
import unittest
from pathlib import Path

DIRECTORY = Path(__file__).resolve().parent.parent / ".github/workflows"
READY_PR = "github.event_name != 'pull_request' || !github.event.pull_request.draft"
TYPES = ["opened", "synchronize", "reopened", "ready_for_review"]
OVERRIDES = ("always()", "cancelled()", "failure()", "success()")


def triggers(text):
    """The pull_request types of a workflow, [] for the default ones, or None when it has none."""
    on = re.search(r"(?ms)^on:\n(.*?)^\S", text)
    if not on or not re.search(r"(?m)^  pull_request:", on.group(1)):
        return None
    types = re.search(r"(?m)^  pull_request:\n    types: \[(.*)\]", on.group(1))
    return [t.strip() for t in types.group(1).split(",")] if types else []


def jobs(text):
    """Each job's name, needs and condition (a folded condition joined into one line)."""
    body = text.split("\njobs:\n", 1)[1]
    for match in re.finditer(r"(?ms)^  ([\w-]+):\n(.*?)(?=^  [\w-]+:\n|\Z)", body):
        name, job = match.groups()
        needs = re.search(r"(?m)^    needs:", job) is not None
        condition = re.search(r"(?m)^    if: (.*)\n((?:      .*\n)*)", job)
        if condition is None:
            yield name, needs, ""
            continue
        head, rest = condition.groups()
        text = " ".join(line.strip() for line in rest.splitlines()) if head == ">-" else head
        yield name, needs, text.strip()


class DraftSwitch(unittest.TestCase):
    def test_pull_request_workflows_skip_runner_allocation_for_drafts(self):
        failures = []
        for path in sorted(DIRECTORY.glob("*.yml")):
            text = path.read_text()
            types = triggers(text)
            if types is None or (types and set(types) <= {"closed"}):
                continue
            if not (types and set(types) <= {"labeled", "unlabeled"}):
                failures += [f"{path.name}: missing pull_request.types entry {t}" for t in TYPES if t not in types]
            for name, needs, condition in jobs(text):
                compact = "".join(condition.split())
                if (not needs or any(f in compact for f in OVERRIDES)) and condition != READY_PR \
                        and not condition.startswith(f"({READY_PR}) && "):
                    failures.append(f"{path.name}: jobs.{name} needs a draft guard")
        self.assertEqual(failures, [])

    def test_the_reader_sees_a_folded_condition_and_a_missing_guard(self):
        text = "on:\n  pull_request:\nname: x\njobs:\n  a:\n    if: >-\n      one &&\n      two\n    runs-on: x\n  b:\n    needs: a\n"
        self.assertEqual(triggers(text), [])
        self.assertEqual(list(jobs(text)), [("a", False, "one && two"), ("b", True, "")])


if __name__ == "__main__":
    unittest.main()
