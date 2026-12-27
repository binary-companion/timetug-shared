"""Pins the shape of the NuGet jobs of .github/workflows/release.yml and runs their shell steps.

The steps are taken from the workflow and executed, so the real scripts are what is tested: the version choice
(release tag, dry-run input, run number) and the notice when trusted publishing is not configured."""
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


def run_step(script, env, cwd=None):
    with tempfile.TemporaryDirectory() as directory:
        output = Path(directory) / 'output'
        output.write_text('')
        environment = {'PATH': os.environ['PATH'], 'GITHUB_OUTPUT': str(output), **env}
        result = subprocess.run(['bash', '-c', script], capture_output=True, text=True, env=environment, cwd=cwd)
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
        build = step(job, 'Build the engine library (the version is stamped in through TIMETUG_ENGINE_VERSION)')
        self.assertEqual(build['env'], {'TIMETUG_ENGINE_VERSION': '${{ needs.nuget-version.outputs.version }}'})
        self.assertIn('cargo build --release --locked -p timetug-engine-c --target $env:TRIPLE', build['run'])
        self.assertEqual({i['triple'] for i in include}, {'x86_64-pc-windows-msvc', 'aarch64-pc-windows-msvc'})
        self.assertEqual(job['env']['TRIPLE'], '${{ matrix.triple }}')
        self.assertNotIn('swift', yaml.safe_dump(job).lower())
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

    def test_dispatch_has_a_prerelease_input_that_defaults_to_empty(self):
        prerelease = self.on['workflow_dispatch']['inputs']['prerelease']
        self.assertEqual(prerelease['type'], 'string')
        self.assertEqual(prerelease['default'], '')
        self.assertFalse(prerelease['required'])

    def test_a_prerelease_is_published_from_v2_only_and_notifies_nobody(self):
        condition = self.jobs['publish']['if']
        self.assertIn("github.ref == 'refs/heads/v2'", condition)
        self.assertIn("inputs.prerelease != ''", condition)
        self.assertIn("github.event_name == 'workflow_dispatch'", condition)
        self.assertEqual(self.jobs['publish']['outputs']['prerelease'], '${{ steps.version.outputs.prerelease }}')
        self.assertIn("needs.publish.outputs.prerelease != 'true'", self.jobs['notify']['if'])
        # The GitHub release of a prerelease is marked as one.
        script = step(self.jobs['publish'], 'Create the draft release')['run']
        self.assertIn('--prerelease', script)
        self.assertEqual(step(self.jobs['publish'], 'Create the draft release')['env']['IS_PRERELEASE'],
                         '${{ steps.version.outputs.prerelease }}')

    def test_the_github_release_is_a_prerelease_only_for_a_prerelease(self):
        script = step(self.jobs['publish'], 'Create the draft release')['run']
        with tempfile.TemporaryDirectory() as directory:
            fake = Path(directory) / 'gh'
            calls = Path(directory) / 'calls'
            fake.write_text(f'#!/bin/bash\necho "$@" >> {calls}\n[ "$1 $2" = "release view" ] && exit 1\nexit 0\n')
            fake.chmod(0o755)
            base = {'PATH': f'{directory}:{os.environ["PATH"]}', 'SHA': 'abc'}
            for is_prerelease, version in (('true', '2.0.0-alpha.1'), ('', '1.2.3')):
                calls.write_text('')
                result, outputs = run_step(script, {**base, 'VERSION': version, 'IS_PRERELEASE': is_prerelease})
                self.assertEqual(result.returncode, 0, result.stderr)
                create = [line for line in calls.read_text().splitlines() if line.startswith('release create')][0]
                self.assertEqual('--prerelease' in create, is_prerelease == 'true', create)
                self.assertIn(f'release create {version} --draft --target abc --title {version}', create)

    def test_a_prerelease_package_version_is_accepted(self):
        script = step(self.jobs['nuget-version'], 'Choose the package version')['run']
        result, outputs = run_step(script, {'RELEASED': '2.0.0-alpha.1', 'REQUESTED': '', 'RUN_NUMBER': '7'})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(outputs, {'version': '2.0.0-alpha.1'})

    def test_the_workflow_builds_with_cargo_and_the_swift_package_is_only_the_xcframework(self):
        text = WORKFLOW.read_text(encoding='utf-8')
        self.assertNotIn('swift test', text)
        self.assertIn('scripts/dev/build-xcframework.sh --release', text)
        self.assertNotIn('Package.resolved', text)
        self.assertIn('cargo-dependency-version.py Cargo.lock calendar-connectors', text)

    def test_push_preflight_is_separate_and_read_only(self):
        self.assertEqual(self.on['push'], {'branches': ['main']})
        self.assertEqual(self.workflow['permissions'], {})
        job = self.jobs['preflight']
        self.assertEqual(job['if'], "github.event_name == 'push'")
        self.assertEqual(job['permissions'], {'contents': 'read'})
        self.assertNotIn('environment', job)
        checkout, classify = job['steps']
        self.assertRegex(checkout['uses'], r'^actions/checkout@[0-9a-f]{40}$')
        self.assertEqual(checkout['with'], {'fetch-depth': 0, 'persist-credentials': False})
        self.assertEqual(classify['env'], {'BEFORE': '${{ github.event.before }}', 'AFTER': '${{ github.event.after }}'})
        self.assertNotIn('${{', classify['run'])
        self.assertEqual(job['outputs'], {'classification': '${{ steps.classify.outputs.classification }}'})
        self.assertEqual(classify['id'], 'classify')

    def test_concurrency_queues_runs_instead_of_replacing_a_pending_one(self):
        # queue: max keeps up to 100 pending runs of the group. Without it a new push replaces the pending
        # run, so a docs push could drop a queued code release (and its semver labels) before it started.
        self.assertEqual(self.workflow['concurrency'],
                         {'group': 'release', 'cancel-in-progress': False, 'queue': 'max'})

    def test_the_queue_limit_and_its_effect_are_documented(self):
        agents = (ROOT / 'AGENTS.md').read_text(encoding='utf-8')
        self.assertIn('queue: max', agents)
        self.assertIn('100 pending runs', agents)
        self.assertIn('no longer replaces a pending code release', agents)

    def test_preflight_outputs_the_classification_of_the_whole_push(self):
        script = step(self.jobs['preflight'], 'Classify the push')['run']
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            env = {'GIT_CONFIG_NOSYSTEM': '1', 'GIT_CONFIG_GLOBAL': os.devnull}

            def git(*args):
                return subprocess.check_output(['git', *args], cwd=root, text=True,
                                               env={**os.environ, **env}).strip()

            def commit(file):
                (root / file).write_text(file)
                git('add', file)
                git('commit', '--quiet', '-m', 'fixture')
                return git('rev-parse', 'HEAD')

            git('init', '--quiet', '--object-format=sha1')
            git('config', 'user.name', 'Fixture')
            git('config', 'user.email', 'fixture@example.com')
            base = commit('lib.rs')
            docs = commit('README.md')
            code = commit('engine.rs')
            classifier = root / 'scripts' / 'ci' / 'classify-push.py'
            classifier.parent.mkdir(parents=True)
            classifier.write_bytes((ROOT / 'scripts' / 'ci' / classifier.name).read_bytes())
            for before, after, expected in ((base, docs, 'docs-only'), (docs, code, 'not-docs-only'),
                                            (base, code, 'not-docs-only'), ('0' * 40, docs, 'not-docs-only'),
                                            ('--help', docs, 'not-docs-only')):
                with self.subTest(before=before, after=after):
                    result, outputs = run_step(script, {**env, 'BEFORE': before, 'AFTER': after}, cwd=root)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertEqual(outputs, {'classification': expected})

    def test_publish_requires_an_explicit_release_candidate_or_an_eligible_dispatch(self):
        publish = self.jobs['publish']
        self.assertEqual(publish['needs'], 'preflight')
        # !cancelled() overrides implicit success(): manual runs have a skipped preflight.
        # Only a successful, affirmative push classification can take the push branch.
        condition = ' '.join(publish['if'].split())
        self.assertEqual(condition, "${{ !cancelled() && ( "
                         "(github.event_name == 'push' && github.ref == 'refs/heads/main' && "
                         "needs.preflight.result == 'success' && needs.preflight.outputs.classification == 'not-docs-only') || "
                         "(github.event_name == 'workflow_dispatch' && inputs.publish && "
                         "(github.ref == 'refs/heads/main' || (github.ref == 'refs/heads/v2' && inputs.prerelease != ''))) ) }}")

    def test_downstream_gates_skip_docs_pushes_but_build_on_dry_dispatches(self):
        # Dry runs have no publish outputs; the dispatch-only alternative starts both builds.
        # A docs push has no publish outputs either, but cannot take that alternative.
        gates = {
            'nuget-version': ('publish', "${{ !cancelled() && ("
                              "(needs.publish.result == 'success' && needs.publish.outputs.version != '') || "
                              "(github.event_name == 'workflow_dispatch' && !inputs.publish)) }}"),
            'swift-package': ('nuget-version', "${{ !cancelled() && needs.nuget-version.result == 'success' }}"),
            'nuget-native': ('nuget-version', "${{ !cancelled() && needs.nuget-version.result == 'success' }}"),
            'nuget-pack': (['nuget-version', 'nuget-native', 'sbom'], "${{ !cancelled() && needs.nuget-native.result == 'success' && needs.sbom.result == 'success' }}"),
            'release-swift': (['publish', 'swift-package', 'nuget-pack'], "${{ !cancelled() && needs.publish.outputs.created == 'true' "
                              "&& needs.swift-package.result == 'success' && needs.nuget-pack.result == 'success' }}"),
            'notify': (['publish', 'release-swift'], "needs.release-swift.result == 'success' "
                       "&& needs.publish.outputs.created == 'true' && needs.publish.outputs.prerelease != 'true'"),
            'publish-nuget': (['publish', 'nuget-version', 'nuget-pack', 'release-swift'],
                              "${{ !cancelled() && needs.publish.outputs.version != '' && needs.nuget-pack.result == 'success' "
                              "&& (needs.release-swift.result == 'success' || needs.publish.outputs.created == 'false') }}"),
        }
        for name, (needs, condition) in gates.items():
            with self.subTest(job=name):
                self.assertEqual(self.jobs[name]['needs'], needs)
                self.assertEqual(' '.join(self.jobs[name]['if'].split()), condition)

    def test_nothing_is_drafted_or_built_until_platform_ci_passed(self):
        job = self.jobs['publish']
        names = [s.get('name') for s in job['steps']]
        self.assertLess(names.index('Compute the version'), names.index('Wait for the platform CI jobs'))
        self.assertLess(names.index('Wait for the platform CI jobs'), names.index('Create the draft release'))
        waiting = step(job, 'Wait for the platform CI jobs')
        self.assertEqual(waiting['run'], 'scripts/release/wait-for-platform-ci.py')
        # A v2 prerelease has no push run of CI on main to wait for.
        self.assertEqual(waiting['if'], "steps.version.outputs.version != '' && steps.version.outputs.prerelease != 'true'")
        self.assertNotIn('continue-on-error', waiting)
        self.assertEqual(job['permissions']['actions'], 'read')

    def test_a_later_push_to_main_does_not_cancel_the_ci_run_a_release_waits_for(self):
        ci = yaml.safe_load((ROOT / '.github' / 'workflows' / 'ci.yml').read_text(encoding='utf-8'))
        self.assertEqual(ci['concurrency']['group'], "ci-${{ github.event_name == 'push' && github.sha || github.ref }}")
        self.assertIs(ci['concurrency']['cancel-in-progress'], True, 'a newer run of a pull request still replaces the old one')

    def test_an_existing_release_is_not_created_again_or_announced_twice(self):
        job = self.jobs['publish']
        script = step(job, 'Create the draft release')['run']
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
        self.assertIn("created == 'true'", self.jobs['notify']['if'])
        self.assertIn("created == 'true'", step(job, 'Record the connector version in the release notes')['if'])

    def test_a_draft_left_by_a_failed_run_is_finished_not_recreated(self):
        script = step(self.jobs['publish'], 'Create the draft release')['run']
        with tempfile.TemporaryDirectory() as directory:
            fake = Path(directory) / 'gh'
            calls = Path(directory) / 'calls'
            fake.write_text(f'#!/bin/bash\necho "$@" >> {calls}\n[ "$1 $2" = "release view" ] && {{ echo true; exit 0; }}\nexit 0\n')
            fake.chmod(0o755)
            env = {'PATH': f'{directory}:{os.environ["PATH"]}', 'VERSION': '1.2.3', 'SHA': 'abc', 'IS_PRERELEASE': ''}
            result, outputs = run_step(script, env)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(outputs, {'created': 'true'})
            self.assertNotIn('release create', calls.read_text())

    def test_a_draft_of_a_later_commit_is_not_taken_over_by_an_older_run(self):
        script = step(self.jobs['publish'], 'Create the draft release')['run']
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            env = {**os.environ, 'GIT_CONFIG_NOSYSTEM': '1', 'GIT_CONFIG_GLOBAL': os.devnull}

            def git(*args):
                return subprocess.check_output(['git', *args], cwd=root, text=True, env=env).strip()

            git('init', '--quiet')
            commits = []
            for message in ('older', 'newer'):
                git('-c', 'user.name=t', '-c', 'user.email=t@example.com', 'commit', '--quiet', '--allow-empty', '-m', message)
                commits.append(git('rev-parse', 'HEAD'))
            older, newer = commits
            fake = root / 'gh'
            fake.write_text('#!/bin/bash\ncase "$*" in\n  *isDraft*) echo true ;;\n  *targetCommitish*) echo "$TARGET" ;;\nesac\n')
            fake.chmod(0o755)
            for sha, target, allowed in ((older, newer, False), (newer, older, True), (newer, newer, True)):
                with self.subTest(sha=sha, target=target):
                    result, outputs = run_step(script, {'PATH': f'{directory}:{os.environ["PATH"]}', 'VERSION': '1.2.3',
                                                        'SHA': sha, 'TARGET': target, 'IS_PRERELEASE': ''}, cwd=root)
                    self.assertEqual(result.returncode == 0, allowed, result.stdout + result.stderr)
                    self.assertEqual(outputs, {'created': 'true'} if allowed else {})

    def test_assets_are_not_replaced_when_the_tag_belongs_to_another_commit(self):
        script = step(self.jobs['release-swift'], 'Upload the asset, tag the release commit, publish the release')['run']
        for tagged, parent, allowed in (('release', 'this', True), ('this', 'before', True), ('release', 'other', False)):
            with self.subTest(tagged=tagged, parent=parent), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                for path in ('swift-release/TimeTugEngineFFI-1.2.3.xcframework.zip', 'sbom-release/TimeTugEngineFFI.cdx.json',
                             'sbom-release/TimeTug.Engine.cdx.json', 'nuget-release/TimeTug.Engine.1.2.3.nupkg'):
                    (root / path).parent.mkdir(exist_ok=True)
                    (root / path).write_text('x')
                calls = root / 'calls'
                stubs = {'gh': f'#!/bin/bash\necho "$@" >> {calls}\ncase "$*" in *"/commits/1.2.3 "*) echo "{tagged} {parent}" ;; esac\n',
                         'cosign': '#!/bin/bash\n', 'sha256sum': '#!/bin/bash\n'}
                for name, text in stubs.items():
                    (root / name).write_text(text)
                    (root / name).chmod(0o755)
                result, _ = run_step(script, {'PATH': f'{directory}:{os.environ["PATH"]}', 'VERSION': '1.2.3', 'SHA': 'this',
                                              'REPO': 'o/r'}, cwd=root)
                self.assertEqual(result.returncode == 0, allowed, result.stdout + result.stderr)
                self.assertEqual('release upload' in calls.read_text(), allowed)

    def test_the_tag_is_made_on_a_release_commit_after_the_asset_and_before_publishing(self):
        job = self.jobs['release-swift']
        self.assertEqual(job['environment'], 'publish')
        self.assertEqual(job['permissions'], {'contents': 'write', 'id-token': 'write'})
        script = step(job, 'Upload the asset, tag the release commit, publish the release')['run']
        order = [script.index(marker) for marker in ('gh release upload', 'tag-release-commit.sh', 'release edit')]
        self.assertEqual(order, sorted(order), 'asset, then release commit and tag, then publish')
        self.assertIn('cp swift-release/Package.swift Package.swift', script)
        self.assertIn('scripts/release/tag-release-commit.sh "$VERSION" "$SHA" Package.swift Cargo.toml Cargo.lock', script,
                      'the release commit carries the release manifest and the stamped version')
        checkout = job['steps'][0]
        self.assertTrue(checkout['uses'].startswith('actions/checkout@'), 'the scripts and manifests come from a checkout')
        self.assertIs(checkout['with']['persist-credentials'], False)
        self.assertNotIn('${{', script)
        self.assertIn('release-swift', self.jobs['notify']['needs'])
        self.assertIn('release-swift', self.jobs['publish-nuget']['needs'])

    def test_a_dry_run_builds_the_swift_package_and_uploads_it_untagged(self):
        job = self.jobs['swift-package']
        self.assertEqual(job['needs'], 'nuget-version')
        self.assertEqual(job['permissions'], {'contents': 'read'})
        self.assertTrue(any(s.get('uses', '').startswith('actions/upload-artifact@') for s in job['steps']))
        self.assertNotIn('release-swift', job.get('needs', ''))


if __name__ == '__main__':
    unittest.main()
