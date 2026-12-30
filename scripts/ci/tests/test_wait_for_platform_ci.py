import importlib.util
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[3]
spec = importlib.util.spec_from_file_location('wait_for_platform_ci', ROOT / 'scripts' / 'release' / 'wait-for-platform-ci.py')
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)

# Runs on a platform runner, but only repackages what the dotnet-windows jobs built; nuget-pack repeats it for a release.
NOT_WAITED_FOR = {'dotnet-rust-package'}


def job(name, conclusion='success', runner=7):
    running = conclusion == 'running'
    return {'name': name, 'status': 'in_progress' if running else 'completed',
            'conclusion': None if running else conclusion, 'runner_id': runner}


def jobs(**overrides):
    """All platform jobs succeeded, except as overridden (underscores for dashes); None removes a job."""
    changed = {name.replace('_', '-'): value for name, value in overrides.items()}
    found = {name: job(name) for name in gate.PLATFORM_JOBS}
    for name, value in changed.items():
        if value is None:
            del found[name]
        else:
            found[name] = job(name, *value) if isinstance(value, tuple) else job(name, value)
    return list(found.values())


class Clock:
    def __init__(self):
        self.now = 0

    def __call__(self):
        return self.now

    def sleep(self, seconds):
        self.now += seconds


def run(*snapshots, timeout=600):
    """Feeds one snapshot per poll; the last one repeats."""
    queue = list(snapshots)
    clock = Clock()

    def fetch():
        item = queue.pop(0) if len(queue) > 1 else queue[0]
        if isinstance(item, Exception):
            raise item
        return item

    return gate.wait(fetch, timeout=timeout, interval=60, clock=clock, sleep=clock.sleep)


class WaitForPlatformCi(unittest.TestCase):
    def test_all_platform_jobs_succeeded(self):
        self.assertIsNone(run(jobs()))

    def test_waits_for_a_run_that_has_not_appeared_and_for_running_jobs(self):
        self.assertIsNone(run([], jobs(macos='running'), jobs()))

    def test_a_job_that_ran_and_failed_blocks_at_once(self):
        self.assertIn('linux: failure', run(jobs(linux='failure', macos='running'), jobs()))

    def test_a_job_cancelled_on_its_runner_blocks_at_once(self):
        self.assertIn('macos: cancelled', run(jobs(macos='cancelled'), jobs()))

    def test_a_skipped_job_blocks_at_once(self):
        self.assertIn('swift-bindings: skipped', run(jobs(swift_bindings=('skipped', 0)), jobs()))

    def test_a_job_that_got_no_runner_is_waited_for_until_it_is_rerun(self):
        for runner in (0, None):
            for conclusion in ('cancelled', 'failure'):
                with self.subTest(runner=runner, conclusion=conclusion):
                    self.assertIsNone(run(jobs(macos=(conclusion, runner)), jobs(macos='running'), jobs()))

    def test_a_job_that_never_gets_a_runner_blocks_at_the_timeout(self):
        problem = run(jobs(macos=('cancelled', 0)))
        self.assertIn('Timed out', problem)
        self.assertIn('macos', problem)

    def test_a_job_that_never_appears_blocks_at_the_timeout(self):
        self.assertIn('windows-arm64', run(jobs(windows_arm64=None)))

    def test_a_failing_query_never_passes(self):
        self.assertIn('Timed out', run(RuntimeError('API down')))

    def test_a_failing_query_is_retried(self):
        self.assertIsNone(run(RuntimeError('API down'), jobs()))

    def test_every_platform_job_of_ci_is_waited_for(self):
        ci = yaml.safe_load((ROOT / '.github' / 'workflows' / 'ci.yml').read_text(encoding='utf-8'))['jobs']
        self.assertLessEqual(set(gate.PLATFORM_JOBS), set(ci), 'the gate names a job ci.yml does not have')
        off_ubuntu = {name for name, body in ci.items() if not body['runs-on'].startswith('ubuntu')}
        self.assertLessEqual(off_ubuntu - NOT_WAITED_FOR, set(gate.PLATFORM_JOBS))
        self.assertLessEqual({'linux', 'dotnet-linux', 'kotlin-bindings'}, set(gate.PLATFORM_JOBS))


if __name__ == '__main__':
    unittest.main()
