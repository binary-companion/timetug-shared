#!/usr/bin/env python3
"""Opt-in live capture for the #198 synthetic duplicate-decision replay.

Never run by CI. First emit the exact rendered provider requests with:

  TT_SAME_APPOINTMENT_REPLAY_MANIFEST=/tmp/trials.json \
    cargo test --locked -p timetug-engine same_appointment_replay_live_manifest -- --ignored

Then run this script, for example:

  scripts/dev/replay-same-appointment.py --manifest /tmp/trials.json --out /tmp/results.jsonl \
    --fixture crates/timetug-engine/src/tests/data/same-appointment-replay.json

Provider access:
  gpt, jev  TT_REPLAY_GATEWAY_URL and TT_REPLAY_API_KEY (OpenAI Responses / Jev System One).
  claude    The gateway's Anthropic /v1/messages route when it accepts the request, otherwise
            a signed-in `claude` CLI fallback (tools off, session persistence off).
  apple     `swiftc` plus macOS FoundationModels; compiles replay-same-appointment-apple.swift.
Missing access is printed and skipped. Skipped or failed trials are recorded as errors (`E`) when
--fixture is given. Only the synthetic titles and derived evidence leave the machine, never raw
locations, notes or correction history. Review provider metadata in the fixture when models,
adapters or fallbacks change.
"""
import argparse
import concurrent.futures
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from collections import OrderedDict

VALID = {'same', 'different', 'unsure'}
PROVIDERS = ['apple', 'jev', 'gpt', 'claude']
VARIANTS = ['five_field_baseline', 'wording_alone', 'description_mention_alone', 'richer_derived_signals']
ANSWER_CODES = {'same': 'S', 'different': 'D', 'unsure': 'U'}


def choice_text(text):
    doc = json.loads(text)
    if not isinstance(doc, dict) or set(doc) != {'choice'} or doc['choice'] not in VALID:
        raise ValueError('bad selector')
    return doc['choice']


def request_json(url, body, headers, timeout=90):
    request = urllib.request.Request(url, data=json.dumps(body).encode(), headers=headers)
    with urllib.request.urlopen(request, timeout=timeout) as response:
        return json.load(response)


def gateway_access(args):
    base = (args.gateway or os.environ.get('TT_REPLAY_GATEWAY_URL', '')).rstrip('/')
    key = args.api_key or os.environ.get('TT_REPLAY_API_KEY', '')
    key_file = args.key_file or os.environ.get('TT_REPLAY_API_KEY_FILE', '')
    if not key and key_file:
        with open(os.path.expanduser(key_file)) as handle:
            key = handle.read().strip()
    return base, key


def gpt_call(gateway, key, trial):
    doc = request_json(
        gateway + '/v1/responses',
        trial['body'],
        {'Authorization': 'Bearer ' + key, 'Content-Type': 'application/json'},
    )
    if doc.get('status') != 'completed':
        raise ValueError('status ' + str(doc.get('status')))
    messages = [item for item in (doc.get('output') or []) if item.get('type') == 'message']
    if len(messages) != 1:
        raise ValueError('message count ' + str(len(messages)))
    parts = messages[0].get('content') or []
    if len(parts) != 1 or parts[0].get('type') != 'output_text':
        raise ValueError('bad output part')
    return choice_text(parts[0].get('text', '')), 'gateway'


def jev_call(gateway, key, trial):
    doc = request_json(
        gateway + '/v1/systemone',
        trial['body'],
        {'Authorization': 'Bearer ' + key, 'Content-Type': 'application/json'},
    )
    answer = (doc.get('answers') or {}).get('decision') or {}
    if answer.get('type') != 'choice' or answer.get('choice') not in VALID:
        raise ValueError('bad jev choice')
    return answer['choice'], 'gateway'


def claude_gateway_call(gateway, key, trial):
    doc = request_json(
        gateway + '/v1/messages',
        trial['body'],
        {'x-api-key': key, 'anthropic-version': '2023-06-01', 'Content-Type': 'application/json'},
    )
    texts = [block.get('text', '') for block in (doc.get('content') or []) if block.get('type') == 'text']
    if len(texts) != 1:
        raise ValueError('bad anthropic text blocks')
    return choice_text(texts[0].strip())


def claude_cli_call(trial):
    body = trial['body']
    schema = json.dumps(body['output_config']['format']['schema'], separators=(',', ':'))
    evidence = '\n'.join(block['text'] for block in body['messages'][0]['content'])
    command = [
        'claude', '-p', '--model', body['model'],
        '--system-prompt', body['system'],
        '--json-schema', schema,
        '--output-format', 'json',
        '--no-session-persistence',
        '--disable-slash-commands',
        '--strict-mcp-config', '--mcp-config', '{"mcpServers":{}}',
        '--tools', '', '--', evidence,
    ]
    completed = subprocess.run(
        command, capture_output=True, text=True, timeout=180, stdin=subprocess.DEVNULL)
    if completed.returncode != 0:
        raise RuntimeError(
            'claude rc=' + str(completed.returncode) + ' ' + completed.stderr[:160].replace('\n', ' '))
    doc = json.loads(completed.stdout)
    if doc.get('is_error'):
        raise RuntimeError('claude is_error ' + str(doc.get('result'))[:120])
    result = doc.get('result')
    if not isinstance(result, str):
        raise ValueError('missing result string')
    return choice_text(result.strip())


def claude_call(gateway, key, trial):
    fallback_error = None
    if gateway and key:
        try:
            return claude_gateway_call(gateway, key, trial), 'gateway'
        except Exception as error:  # noqa: BLE001 - keep the fallback reason
            fallback_error = 'gateway failed: ' + str(error)[:120]
    if shutil.which('claude'):
        try:
            return claude_cli_call(trial), 'claude-cli'
        except Exception as error:  # noqa: BLE001 - report both attempts
            raise RuntimeError(f'{fallback_error}; Claude Code CLI failed: {error}' if fallback_error else str(error))
    raise RuntimeError(fallback_error or 'no Claude gateway key and no claude CLI')


def call_remote(provider, gateway, key, trial):
    if provider == 'gpt':
        return gpt_call(gateway, key, trial)
    if provider == 'jev':
        return jev_call(gateway, key, trial)
    if provider == 'claude':
        return claude_call(gateway, key, trial)
    raise ValueError(provider)


def run_apple(trials, repeats, outwriter):
    swift_source = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'replay-same-appointment-apple.swift')
    swiftc = shutil.which('swiftc')
    if not swiftc or not os.path.isfile(swift_source):
        print('apple: unavailable (needs swiftc and replay-same-appointment-apple.swift)', flush=True)
        return
    with tempfile.TemporaryDirectory(prefix='tt198-apple-') as work:
        runner = os.path.join(work, 'apple_runner')
        compile_result = subprocess.run(
            [swiftc, swift_source, '-o', runner], capture_output=True, text=True, timeout=300)
        if compile_result.returncode != 0:
            print('apple: unavailable (FoundationModels compile failed: '
                  + compile_result.stderr.strip()[-300:] + ')', flush=True)
            return
        todo = []
        for trial in trials:
            for repeat in range(1, repeats + 1):
                todo.append((f"{trial['case']}|{trial['variant']}|{repeat}", trial['local']))
        batch_size = 15
        while todo:
            batch = todo[:batch_size]
            input_path = os.path.join(work, 'in.json')
            output_path = os.path.join(work, 'out.json')
            if os.path.exists(output_path):
                os.unlink(output_path)
            with open(input_path, 'w') as handle:
                json.dump([{'key': key, 'request': request} for key, request in batch], handle)
            rows = {}
            try:
                completed = subprocess.run(
                    [runner, input_path, output_path], capture_output=True, text=True, timeout=420)
                if os.path.exists(output_path):
                    with open(output_path) as handle:
                        for line in handle:
                            line = line.strip()
                            if line:
                                row = json.loads(line)
                                rows[row['key']] = row
                if completed.returncode != 0:
                    print('apple: runner rc ' + str(completed.returncode), flush=True)
            except subprocess.TimeoutExpired:
                print('apple: batch timed out', flush=True)
            for key, _ in batch:
                case, variant, repeat_text = key.split('|')
                row = rows.get(key)
                base = {'provider': 'apple', 'case': case, 'variant': variant, 'repeat': int(repeat_text)}
                if row and row.get('answer') in VALID:
                    outwriter({**base, 'answer': row['answer'], 'via': 'foundation-models'})
                else:
                    outwriter({**base, 'error': (row or {}).get('error') or 'missing apple answer'})
            todo = todo[batch_size:]
        print('apple: done', flush=True)


def update_fixture(fixture_path, fixture, rows, providers_run):
    answers = {}
    for row in rows:
        if row['provider'] not in providers_run or 'answer' not in row:
            continue
        answers[(row['provider'], row['case'], row['variant'], row['repeat'])] = row['answer']
    counts = {}
    for group in ['pending', 'counterfactual']:
        counts[group] = {}
        for provider in PROVIDERS:
            counts[group][provider] = {}
            for variant in VARIANTS:
                counts[group][provider][variant] = {
                    'same': 0, 'different': 0, 'unsure': 0, 'errors': 0, 'false_merges': 0}
    repeats = fixture['repeats']
    for case in fixture['cases']:
        group = 'counterfactual' if case['blocked'] else 'pending'
        case['answers'] = {}
        for provider in PROVIDERS:
            case['answers'][provider] = {}
            for variant in VARIANTS:
                letters = []
                for repeat in range(1, repeats + 1):
                    answer = answers.get((provider, case['id'], variant, repeat))
                    code = ANSWER_CODES.get(answer, 'E')
                    letters.append(code)
                    metric = {'S': 'same', 'D': 'different', 'U': 'unsure', 'E': 'errors'}[code]
                    counts[group][provider][variant][metric] += 1
                    if code == 'S' and case['expected'] == 'different':
                        counts[group][provider][variant]['false_merges'] += 1
                case['answers'][provider][variant] = ''.join(letters)
    fixture['counts'] = counts
    order = ['schema', 'case_source', 'recorded', 'repeats', 'variants', 'providers', 'cases', 'counts']
    output = OrderedDict((key, fixture[key]) for key in order if key in fixture)
    with open(fixture_path, 'w') as handle:
        json.dump(output, handle, indent=2, ensure_ascii=False)
        handle.write('\n')
    return counts


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--manifest', required=True, help='trials.json written by the ignored Rust test')
    parser.add_argument('--out', required=True, help='JSONL file for the live rows')
    parser.add_argument('--fixture', help='update answers and counts in this replay fixture')
    parser.add_argument('--provider', action='append', choices=PROVIDERS + ['all'], default=[])
    parser.add_argument('--gateway', help='LiteLLM-style gateway base URL (or TT_REPLAY_GATEWAY_URL)')
    parser.add_argument('--api-key', help='gateway API key (or TT_REPLAY_API_KEY)')
    parser.add_argument('--key-file', help='file with the gateway API key (or TT_REPLAY_API_KEY_FILE)')
    parser.add_argument('--workers', type=int, default=4)
    args = parser.parse_args()

    selected = set(args.provider or ['all'])
    if 'all' in selected:
        selected = set(PROVIDERS)
    with open(args.manifest) as handle:
        manifest = json.load(handle)
    repeats = manifest.get('repeats', 3)
    if repeats < 3:
        parser.error('the replay needs at least three repeats')
    gateway, key = gateway_access(args)

    available = set()
    if gateway and key:
        available.update({'gpt', 'jev', 'claude'})
    else:
        missing = 'missing TT_REPLAY_GATEWAY_URL or TT_REPLAY_API_KEY'
        print(f'gpt: unavailable ({missing})', flush=True)
        print(f'jev: unavailable ({missing})', flush=True)
        if shutil.which('claude'):
            available.add('claude')
            print('claude: gateway unavailable; using signed-in Claude Code CLI fallback', flush=True)
        else:
            print(f'claude: unavailable ({missing}; no claude CLI)', flush=True)
    if 'claude' in selected and 'claude' not in available:
        pass
    elif 'claude' in selected and gateway and key and not shutil.which('claude'):
        print('claude: gateway route will be tried; no claude CLI fallback available', flush=True)
    if 'apple' in selected:
        available.add('apple')

    fixture = None
    if args.fixture:
        with open(args.fixture) as handle:
            fixture = json.load(handle)
        if sorted(case['id'] for case in fixture['cases']) != sorted(
                {trial['case'] for trial in manifest['trials']}):
            parser.error('fixture cases do not match the manifest')
        if selected != set(PROVIDERS):
            print('note: partial provider selection rewrites unselected provider answers as errors (E)', flush=True)

    with open(args.out, 'w'):
        pass

    lock = threading.Lock()
    rows = []

    def write_row(row):
        with lock:
            rows.append(row)
            with open(args.out, 'a') as handle:
                handle.write(json.dumps(row, sort_keys=True) + '\n')
                handle.flush()

    remote_tasks = []
    for provider in ['gpt', 'jev', 'claude']:
        if provider not in selected or provider not in available:
            continue
        for trial in manifest['trials']:
            if trial['provider'] != provider:
                continue
            for repeat in range(1, repeats + 1):
                remote_tasks.append((provider, trial, repeat))
    print(f'remote trials: {len(remote_tasks)}', flush=True)

    def work(task):
        provider, trial, repeat = task
        last = None
        for attempt in range(4):
            try:
                answer, via = call_remote(provider, gateway, key, trial)
                return {'provider': provider, 'case': trial['case'], 'variant': trial['variant'],
                        'repeat': repeat, 'answer': answer, 'via': via}
            except Exception as error:  # noqa: BLE001 - recorded as an error row
                last = error
                message = str(error).lower()
                if '429' in message or 'rate limit' in message or 'overload' in message:
                    time.sleep(5 * (attempt + 1))
                else:
                    time.sleep(1 + attempt)
        return {'provider': provider, 'case': trial['case'], 'variant': trial['variant'],
                'repeat': repeat, 'error': type(last).__name__ + ': ' + str(last)[:200]}

    with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as pool:
        futures = [pool.submit(work, task) for task in remote_tasks]
        finished = 0
        for future in concurrent.futures.as_completed(futures):
            row = future.result()
            write_row(row)
            finished += 1
            if finished % 10 == 0 or 'error' in row:
                print(f"{row['provider']}: {finished}/{len(remote_tasks)} {row['case']} {row['variant']} "
                      f"r{row['repeat']} {row.get('answer', row.get('error'))}", flush=True)

    if 'apple' in selected:
        apple_trials = [trial for trial in manifest['trials'] if trial['provider'] == 'apple']
        run_apple(apple_trials, repeats, write_row)

    errors = sum(1 for row in rows if 'error' in row)
    print(f'rows: {len(rows)} errors: {errors}', flush=True)
    if fixture is not None:
        counts = update_fixture(args.fixture, fixture, rows, available & selected)
        print(f'updated fixture: {args.fixture}', flush=True)
        for group in ['pending', 'counterfactual']:
            for provider in PROVIDERS:
                for variant in VARIANTS:
                    total = counts[group][provider][variant]
                    print(f"{group:14} {provider:6} {variant:26} "
                          f"S={total['same']:2} D={total['different']:2} U={total['unsure']:2} "
                          f"E={total['errors']} FM={total['false_merges']}", flush=True)


if __name__ == '__main__':
    sys.exit(main())
