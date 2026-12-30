#!/usr/bin/env python3
"""Waits until every platform job of CI has succeeded for one commit of main; release.yml runs this before it publishes.

    REPO=owner/name SHA=<commit> GH_TOKEN=<token with actions: read> scripts/release/wait-for-platform-ci.py

Exits 0 only when every job in PLATFORM_JOBS succeeded in the CI run of the push of SHA. A job that ran and ended any
other way, or was skipped, fails at once. A job that never got a runner is waited for, because retry-runners.yml
reruns it. The timeout fails too: a release is never published without these jobs. To recover, rerun the failed CI
jobs, then the failed Release jobs.
"""
import json
import os
import subprocess
import sys
import time

# The job ids of ci.yml that build or test on a platform.
PLATFORM_JOBS = ('macos', 'linux', 'windows-x64', 'windows-arm64', 'dotnet-windows-x64', 'dotnet-windows-arm64',
                 'dotnet-linux', 'swift-bindings', 'kotlin-bindings')
# Hosted macOS runners are often not assigned, and retry-runners.yml needs up to two hours to give up.
TIMEOUT_SECONDS = 3 * 60 * 60
INTERVAL_SECONDS = 60


def wait(fetch, timeout=TIMEOUT_SECONDS, interval=INTERVAL_SECONDS, clock=time.monotonic, sleep=time.sleep):
    """Returns None when all platform jobs succeeded, else why not. fetch() returns the CI run's jobs."""
    deadline = clock() + timeout
    while True:
        try:
            found = {job['name']: job for job in fetch()}
        except Exception as error:  # a failed query is not evidence either way; ask again
            print(f'Could not read the CI jobs, retrying: {error}', flush=True)
            found = {}
        pending, bad = [], []
        for name in PLATFORM_JOBS:
            job = found.get(name)
            if job is None or job['status'] != 'completed':
                pending.append(name)
            elif job['conclusion'] == 'success':
                continue
            elif job['conclusion'] != 'skipped' and not job.get('runner_id'):
                pending.append(f'{name} (no runner yet)')
            else:
                bad.append(f"{name}: {job['conclusion']}")
        if bad:
            return 'Platform CI did not pass (' + ', '.join(bad) + ').'
        if not pending:
            return None
        if clock() >= deadline:
            return 'Timed out waiting for platform CI: ' + ', '.join(pending) + '.'
        print('Waiting for platform CI: ' + ', '.join(pending), flush=True)
        sleep(interval)


def gh_api(path):
    return json.loads(subprocess.run(['gh', 'api', path], check=True, capture_output=True, text=True).stdout)


def ci_jobs(repo, sha):
    runs = gh_api(f'repos/{repo}/actions/workflows/ci.yml/runs?head_sha={sha}&event=push&branch=main')['workflow_runs']
    if not runs:
        return []
    return gh_api(f"repos/{repo}/actions/runs/{runs[0]['id']}/jobs?filter=latest&per_page=100")['jobs']


def main():
    repo, sha = os.environ['REPO'], os.environ['SHA']
    problem = wait(lambda: ci_jobs(repo, sha))
    if problem:
        print(f'::error::{problem} Rerun the failed CI jobs for {sha}, then rerun the failed Release jobs.')
        return 1
    print(f'All platform CI jobs passed for {sha}.')
    return 0


if __name__ == '__main__':
    sys.exit(main())
