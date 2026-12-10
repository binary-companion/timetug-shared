"""Pins the shape of the release workflow of .github/workflows/release.yml and runs their shell steps.

The steps are taken from the workflow and executed, so the real scripts are what is tested: the manual
gate (the exact confirm string), the version choice (release tag, dry-run input, run number) and the notice
when trusted publishing is not configured."""
import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[3]
WORKFLOW = ROOT / '.github' / 'workflows' / 'release.yml'
PINNED = re.compile(r'^[\w.-]+/[\w.-]+@[0-9a-f]{40}$')


def load():
    data = yaml.safe_load(WORKFLOW.read_text(encoding='utf-8'))
    # PyYAML reads the key `on` as True.
    return data, data.get('on', data.get(True))


def step(job, name):
    found = [s for s in job['steps'] if s.get('name') == name]
    assert len(found) == 1, f'expected one step named {name!r}'
    return found[0]


def run_step(script, env):
    with tempfile.TemporaryDirectory() as directory:
        output = Path(directory) / 'output'
        output.write_text('')
        environment = {'PATH': os.environ['PATH'], 'GITHUB_OUTPUT': str(output), **env}
        result = subprocess.run(['bash', '-c', script], capture_output=True, text=True, env=environment)
        return result, dict(line.split('=', 1) for line in output.read_text().splitlines() if '=' in line)


PUSH = ROOT / 'scripts' / 'release' / 'nuget-push.sh'
STUB_CURL = r"""#!/usr/bin/env bash
# Answers the OIDC request and the token exchange from files in $STUBS, and records each call.
printf '%s\n' "$*" >> "$STUBS/curl.log"
for arg in "$@"; do
  case "$arg" in @*) cat "${arg#@}" >> "$STUBS/curl-headers.log" ;; esac
done
for arg in "$@"; do
  case "$arg" in
    *oidc.example*) cat "$STUBS/oidc.json"; exit 0 ;;
    *nuget.example*) cat "$STUBS/exchange.json"; printf '\n%s' "$(cat "$STUBS/exchange.status")"; exit 0 ;;
  esac
done
exit 7
"""
STUB_DOTNET = """#!/usr/bin/env bash
printf '%s\\n' "$*" >> "$STUBS/dotnet.log"
"""


def run_push(directory, user='policy-creator', exchange='{"apiKey":"short-lived"}', status='200', oidc=True):
    stubs = Path(directory)
    (stubs / 'bin').mkdir()
    for name, text in (('curl', STUB_CURL), ('dotnet', STUB_DOTNET)):
        path = stubs / 'bin' / name
        path.write_text(text)
        path.chmod(0o755)
    (stubs / 'oidc.json').write_text('{"value":"oidc-token"}')
    (stubs / 'exchange.json').write_text(exchange)
    (stubs / 'exchange.status').write_text(status)
    package = stubs / 'TimeTug.Engine.1.2.3.nupkg'
    package.write_text('x')
    env = {'PATH': f'{stubs / "bin"}:{os.environ["PATH"]}', 'STUBS': str(stubs), 'NUGET_USER': user,
           'NUGET_TOKEN_SERVICE_URL': 'https://nuget.example/api/v2/token'}
    if oidc:
        env.update(ACTIONS_ID_TOKEN_REQUEST_URL='https://oidc.example/token?x=1', ACTIONS_ID_TOKEN_REQUEST_TOKEN='req')
    result = subprocess.run(['bash', str(PUSH), str(package)], capture_output=True, text=True, env=env)
    read = lambda name: (stubs / name).read_text() if (stubs / name).exists() else ''
    return result, read('curl.log'), read('dotnet.log'), read('curl-headers.log')


class NugetPushScriptTests(unittest.TestCase):
    def test_the_oidc_token_is_exchanged_and_the_key_pushes_the_package(self):
        with tempfile.TemporaryDirectory() as directory:
            result, curl, dotnet, headers = run_push(directory)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn('https://oidc.example/token?x=1&audience=https%3A%2F%2Fwww.nuget.org', curl)
            self.assertIn('Authorization: Bearer req', headers)
            self.assertIn('Authorization: Bearer oidc-token', headers)
            self.assertNotIn('Bearer', curl, 'bearer tokens never appear in the arguments')
            self.assertIn('{"username":"policy-creator","tokenType":"ApiKey"}', curl)
            self.assertIn('::add-mask::oidc-token', result.stdout)
            self.assertIn('::add-mask::short-lived', result.stdout)
            self.assertIn('--api-key short-lived', dotnet)
            self.assertIn('--source https://api.nuget.org/v3/index.json --skip-duplicate', dotnet)

    def test_a_refused_exchange_fails_without_pushing(self):
        with tempfile.TemporaryDirectory() as directory:
            result, _, dotnet, _ = run_push(directory, exchange='{"error":"no policy"}', status='401')
            self.assertEqual(result.returncode, 1)
            self.assertIn('token exchange failed (HTTP 401)', result.stdout)
            self.assertEqual(dotnet, '')

    def test_a_reply_without_a_key_fails_without_pushing(self):
        with tempfile.TemporaryDirectory() as directory:
            result, _, dotnet, _ = run_push(directory, exchange='{}')
            self.assertEqual(result.returncode, 1)
            self.assertIn('no apiKey', result.stdout)
            self.assertEqual(dotnet, '')

    def test_missing_oidc_or_user_fails_before_any_request(self):
        for kwargs, message in (({'oidc': False}, 'id-token: write'), ({'user': ''}, 'NUGET_USER is not set')):
            with self.subTest(kwargs=kwargs), tempfile.TemporaryDirectory() as directory:
                result, curl, dotnet, _ = run_push(directory, **kwargs)
                self.assertEqual(result.returncode, 1)
                self.assertIn(message, result.stdout)
                self.assertEqual((curl, dotnet), ('', ''))


class ReleaseNugetJobsTests(unittest.TestCase):
    def setUp(self):
        self.workflow, self.on = load()
        self.jobs = self.workflow['jobs']

    def test_dispatch_has_a_publish_switch_that_defaults_to_true(self):
        publish = self.on['workflow_dispatch']['inputs']['publish']
        self.assertEqual(publish['type'], 'boolean')
        self.assertIs(publish['default'], True)

    def test_the_retired_branch_only_releases_by_a_confirmed_dispatch(self):
        self.assertNotIn('push', self.on, 'a merge to 1.x must not release: the branch is retired')
        self.assertEqual(list(self.on), ['workflow_dispatch'])
        confirm = self.on['workflow_dispatch']['inputs']['confirm']
        self.assertEqual(confirm['type'], 'string')
        self.assertIs(confirm['required'], True)
        self.assertNotIn('default', confirm, 'the operator types the confirmation; it is never pre-filled')

    def test_the_confirm_gate_accepts_only_the_exact_string(self):
        script = step(self.jobs['publish'], 'Confirm the release')['run']
        result, _ = run_step(script, {'CONFIRM': 'release 1.x'})
        self.assertEqual(result.returncode, 0, result.stderr)
        for wrong in ('', 'release 1.0', 'Release 1.x', 'release 1.x ', ' release 1.x', 'release 2.x'):
            with self.subTest(confirm=wrong):
                result, _ = run_step(script, {'CONFIRM': wrong})
                self.assertEqual(result.returncode, 1, f'{wrong!r} must be refused')

    def test_the_legacy_dependent_notify_is_gone(self):
        self.assertNotIn('notify', self.jobs, 'the legacy notify job must be gone: dependents are bumped by hand')
        text = WORKFLOW.read_text(encoding='utf-8')
        self.assertNotIn('library-released', text)
        self.assertNotIn('create-github-app-token', text)
        self.assertNotIn('repos/binary-companion/', text)

    def test_every_action_is_pinned_to_a_commit(self):
        for job_id in ('nuget-native', 'nuget-pack', 'publish-nuget'):
            for s in self.jobs[job_id]['steps']:
                if 'uses' in s:
                    self.assertRegex(s['uses'], PINNED, f'{job_id}: {s["uses"]}')

    def test_native_sets_are_built_on_both_windows_architectures(self):
        job = self.jobs['nuget-native']
        include = job['strategy']['matrix']['include']
        self.assertEqual({(i['runner'], i['rid']) for i in include},
                         {('windows-latest', 'win-x64'), ('windows-11-arm', 'win-arm64')})
        names = [s.get('name', s.get('uses', '')) for s in job['steps']]
        stamp = names.index('Stamp the version into the engine')
        build = names.index('Build the engine library')
        self.assertLess(stamp, build, 'the version must be stamped before the build')
        self.assertIn('stamp-engine-version.py', step(job, 'Stamp the version into the engine')['run'])
        self.assertIn('assemble-native.ps1', step(job, 'Assemble the native set and check its exports')['run'])
        self.assertIn('run-dotnet-tests.ps1', step(job, 'C# tests against the native set')['run'])

    def test_the_package_is_checked_before_it_is_uploaded(self):
        job = self.jobs['nuget-pack']
        self.assertNotIn('environment', job)
        self.assertEqual(job['permissions'], {'contents': 'read'})
        names = [s.get('name') or s.get('uses', '').split('@')[0] for s in job['steps']]
        check = names.index('Check the package')
        upload = names.index('actions/upload-artifact')
        self.assertLess(names.index('C# tests on this architecture'), names.index('Pack'))
        self.assertLess(check, upload)
        self.assertIn('test_pack_inventory.py', step(job, 'Check the package')['run'])
        self.assertIn('-p:RequireNativeAssets=true', step(job, 'Pack')['run'])
        upload_step = job['steps'][upload]
        self.assertEqual(upload_step['with']['if-no-files-found'], 'error')
        self.assertNotIn('if', upload_step, 'the package is uploaded whether or not it is pushed')

    def test_publish_nuget_uses_trusted_publishing_from_the_publish_environment(self):
        job = self.jobs['publish-nuget']
        self.assertEqual(job['environment'], 'publish')
        self.assertEqual(job['permissions'], {'contents': 'read', 'id-token': 'write'})
        self.assertIn("needs.publish.outputs.version != ''", job['if'], 'pushes only for a released version')
        text = yaml.safe_dump(job)
        self.assertNotIn('secrets.', text, 'no stored key')
        self.assertNotIn('NuGet/login', text, 'not on the allowed-actions list')
        push = step(job, 'Push with trusted publishing')
        self.assertEqual(push['run'], 'scripts/release/nuget-push.sh "build/nupkg/TimeTug.Engine.$VERSION.nupkg"')
        self.assertEqual(push['env']['NUGET_USER'], '${{ vars.NUGET_USER }}')
        self.assertNotIn('outputs', push, 'the key is never a step output')
        for s in job['steps'][1:]:
            self.assertEqual(s.get('if'), "steps.setup.outputs.configured == 'true'")

    def test_publish_nuget_skips_with_a_notice_when_not_configured(self):
        script = step(self.jobs['publish-nuget'], 'Check the trusted-publishing setup')['run']
        result, outputs = run_step(script, {'NUGET_USER': ''})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('::notice::nuget.org trusted publishing is not configured; package built and tested, not pushed',
                      result.stdout)
        self.assertEqual(outputs, {'configured': 'false'})
        result, outputs = run_step(script, {'NUGET_USER': 'binary-companion'})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(outputs, {'configured': 'true'})

    def test_the_version_is_the_release_or_the_dry_run_choice(self):
        script = step(self.jobs['nuget-version'], 'Choose the package version')['run']
        cases = [
            ({'RELEASED': '1.4.0', 'REQUESTED': '', 'RUN_NUMBER': '7'}, '1.4.0'),
            ({'RELEASED': '', 'REQUESTED': '1.5.0-rc.1', 'RUN_NUMBER': '7'}, '1.5.0-rc.1'),
            ({'RELEASED': '', 'REQUESTED': '', 'RUN_NUMBER': '7'}, '0.0.0-dryrun.7'),
        ]
        for env, expected in cases:
            with self.subTest(env=env):
                result, outputs = run_step(script, env)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(outputs, {'version': expected})
        result, _ = run_step(script, {'RELEASED': '', 'REQUESTED': 'v1;rm', 'RUN_NUMBER': '7'})
        self.assertEqual(result.returncode, 1)

    def test_a_dry_run_never_tags(self):
        self.assertIn("inputs.publish", self.jobs['publish']['if'])
        self.assertIn("!inputs.publish", self.jobs['nuget-version']['if'])

    def test_an_existing_release_is_not_created_again_or_announced_twice(self):
        job = self.jobs['publish']
        script = step(job, 'Create the tag and the release')['run']
        with tempfile.TemporaryDirectory() as directory:
            fake = Path(directory) / 'gh'
            calls = Path(directory) / 'calls'
            fake.write_text(f'#!/bin/bash\necho "$@" >> {calls}\n[ "$1 $2" = "release view" ] && exit "${{GH_VIEW_EXIT:-1}}"\nexit 0\n')
            fake.chmod(0o755)
            base = {'PATH': f'{directory}:{os.environ["PATH"]}', 'VERSION': '1.2.3', 'SHA': 'abc'}
            for exists, created in (('0', 'false'), ('1', 'true')):
                calls.write_text('')
                result, outputs = run_step(script, {**base, 'GH_VIEW_EXIT': exists})
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(outputs, {'created': created})
                self.assertEqual('release create' in calls.read_text(), created == 'true')
        self.assertIn("created == 'true'", step(job, 'Record the connector version in the release notes')['if'])


class RetiredBranchTests(unittest.TestCase):
    """The retirement is documented where a reader looks first: the README says so in its first lines."""

    def test_the_readme_states_the_retirement_up_front(self):
        text = (ROOT / 'README.md').read_text(encoding='utf-8')
        first_lines = '\n'.join(text.splitlines()[:6])
        self.assertIn('retired', first_lines.lower())
        self.assertIn('1.x', first_lines)
        self.assertIn('Rust', first_lines)
        self.assertIn('main', first_lines)
        self.assertIn('2.0.0', first_lines)

    def test_the_release_docs_describe_the_confirmed_dispatch(self):
        readme = (ROOT / 'README.md').read_text(encoding='utf-8')
        agents = (ROOT / 'AGENTS.md').read_text(encoding='utf-8')
        for name, text in (('README.md', readme), ('AGENTS.md', agents)):
            with self.subTest(document=name):
                self.assertIn('release 1.x', text)
        # The Release flow section of AGENTS.md must not still promise the legacy notify (the inbound
        # calendar-connectors bump, described under CI workflows, still legitimately uses the event type).
        release_flow = agents.split('## Release flow', 1)[1].split('## Dependents', 1)[0]
        self.assertNotIn('library-released', release_flow, 'the legacy notify is gone')
        self.assertNotIn('library-released', readme, 'the legacy notify is gone')


if __name__ == '__main__':
    unittest.main()
