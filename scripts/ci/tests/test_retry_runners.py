"""The "newer run" filter of .github/workflows/retry-runners.yml, run with jq as the workflow runs it."""

import json
import os
import pathlib
import subprocess
import unittest

import yaml

WORKFLOW = pathlib.Path(__file__).resolve().parents[3] / ".github/workflows/retry-runners.yml"


def newer_filter():
    step = yaml.safe_load(WORKFLOW.read_text())["jobs"]["retry"]["steps"][-1]["run"]
    return step.split("--jq '", 1)[1].split("'", 1)[0]


def run(run_id, number, sha, conclusion):
    status = "in_progress" if conclusion is None else "completed"
    return {"id": run_id, "run_number": number, "head_sha": sha, "status": status, "conclusion": conclusion}


THIS = run(100, 10, "aaa", "failure")


def newer(*others, per_commit=""):
    """How many runs stop the retry of THIS. The API lists THIS somewhere among them, in no order we rely on."""
    counts = []
    for listed in ([*others, THIS], [THIS, *others]):
        done = subprocess.run(
            ["jq", "-r", newer_filter()],
            input=json.dumps({"workflow_runs": listed}),
            capture_output=True,
            text=True,
            check=True,
            env={**os.environ, "RUN_ID": "100", "RUN_NUMBER": "10", "HEAD_SHA": "aaa", "PER_COMMIT": per_commit},
        )
        counts.append(int(done.stdout))
    assert counts[0] == counts[1], counts
    return counts[0]


class NewerRunTests(unittest.TestCase):
    def test_a_finished_duplicate_of_the_same_commit_is_ignored(self):
        for conclusion in ("cancelled", "success", "failure"):
            self.assertEqual(newer(run(101, 11, "aaa", conclusion)), 0, conclusion)

    def test_a_live_duplicate_of_the_same_commit_stops_the_retry(self):
        self.assertEqual(newer(run(101, 11, "aaa", None)), 1)

    def test_a_run_of_a_later_commit_stops_the_retry_whatever_its_state(self):
        for conclusion in (None, "success", "failure", "cancelled"):
            self.assertEqual(newer(run(101, 11, "bbb", conclusion)), 1, conclusion)

    def test_a_run_of_an_earlier_commit_is_ignored(self):
        self.assertEqual(newer(run(99, 9, "zzz", "success")), 0)

    def test_ci_of_a_push_is_retried_although_a_later_commit_ran(self):
        # Each push has its own concurrency group, and the release of this commit waits for these jobs.
        for conclusion in (None, "success", "failure", "cancelled"):
            self.assertEqual(newer(run(101, 11, "bbb", conclusion), per_commit="true"), 0, conclusion)
        self.assertEqual(newer(run(101, 11, "aaa", None), per_commit="true"), 1)

    def test_only_ci_runs_of_a_push_have_their_own_group(self):
        env = yaml.safe_load(WORKFLOW.read_text())["jobs"]["retry"]["env"]
        self.assertEqual(
            env["PER_COMMIT"],
            "${{ github.event.workflow_run.name == 'CI' && github.event.workflow_run.event == 'push' }}",
        )

    def test_skipped_runs_never_count(self):
        self.assertEqual(newer(run(101, 11, "bbb", "skipped")), 0)


if __name__ == "__main__":
    unittest.main()
