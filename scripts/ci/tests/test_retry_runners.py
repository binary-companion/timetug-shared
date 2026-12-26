"""The "newest run" filter of .github/workflows/retry-runners.yml, run with jq as the workflow runs it."""

import json
import os
import pathlib
import subprocess
import unittest

import yaml

WORKFLOW = pathlib.Path(__file__).resolve().parents[3] / ".github/workflows/retry-runners.yml"


def newest_filter():
    step = yaml.safe_load(WORKFLOW.read_text())["jobs"]["retry"]["steps"][-1]["run"]
    return step.split("--jq '", 1)[1].split("'", 1)[0]


def run(run_id, sha, conclusion):
    return {"id": run_id, "head_sha": sha, "conclusion": conclusion}


def newest(*runs, this=100, sha="aaa"):
    """The id the workflow compares with the run it wants to rerun; `runs` are newest first, as the API lists them."""
    done = subprocess.run(
        ["jq", "-r", newest_filter()],
        input=json.dumps({"workflow_runs": list(runs)}),
        capture_output=True,
        text=True,
        check=True,
        env={**os.environ, "RUN_ID": str(this), "HEAD_SHA": sha},
    )
    return int(done.stdout)


class NewestRunTests(unittest.TestCase):
    def test_a_cancelled_duplicate_of_the_same_commit_is_ignored(self):
        self.assertEqual(newest(run(101, "aaa", "cancelled"), run(100, "aaa", "failure")), 100)

    def test_a_run_of_a_later_commit_wins_whatever_its_state(self):
        for conclusion in (None, "success", "failure", "cancelled"):
            self.assertEqual(newest(run(101, "bbb", conclusion), run(100, "aaa", "failure")), 101, conclusion)

    def test_a_live_duplicate_of_the_same_commit_wins(self):
        self.assertEqual(newest(run(101, "aaa", None), run(100, "aaa", "failure")), 101)

    def test_skipped_runs_never_count(self):
        self.assertEqual(newest(run(101, "bbb", "skipped"), run(100, "aaa", "failure")), 100)

    def test_the_run_itself_counts_when_it_ended_cancelled(self):
        self.assertEqual(newest(run(100, "aaa", "cancelled")), 100)


if __name__ == "__main__":
    unittest.main()
