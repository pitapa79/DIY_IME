"""Summarize #216 same-runner ABBA lifetime-timing trials of the S1 adapter.

Usage: summarize-adapter-abba.py OUTPUT.json TRIAL_DIR=ARM [TRIAL_DIR=ARM ...]

Each trial directory is the output of run-retained-composition-matrix.py
--lifetime --lifetime-timing. Only completed, physically reviewed cases are
used; the first two warm samples of each trial are excluded as warmup. The
summary is evidence only and never decides adoption by itself.
"""
import hashlib
import json
import statistics
import sys
from collections import defaultdict
from pathlib import Path

WARMUP = 2
FLAGS = ('adapterFastPath', 'coalescedWrites', 'pipelinedHeader', 'bufferedReads', 'coreReuseLauncher')
SEGMENTS = {
    'readyToStarted': ('node-ready', 'node-started'),
    'startedToHostRequest': ('node-started', 'host-request-started'),
    'hostRequest': ('host-request-started', 'host-request-finished'),
    'hostRequestToCallEnded': ('host-request-finished', 'call-ended'),
    'startedToCallEnded': ('node-started', 'call-ended'),
    'callEndedToResolved': ('call-ended', 'node-resolved'),
}


def quantiles(values):
    values = sorted(values)
    if not values:
        return None
    pick = lambda q: values[min(len(values) - 1, int(q * len(values)))]
    return {'n': len(values), 'p50': statistics.median(values), 'p90': pick(0.9),
            'p95': pick(0.95), 'max': values[-1]}


def trial(directory):
    manifest = json.loads((directory / 'manifest.json').read_text(encoding='utf-8-sig'))
    reports = sorted(directory.glob('*-lifetime-timing1.json'))
    if len(reports) != 1:
        raise SystemExit(f'{directory}: expected one lifetime-timing report, found {len(reports)}')
    data = json.loads(reports[0].read_text(encoding='utf-8-sig'))
    result_ms = [r['resultMs'] for r in data['records'][WARMUP:]]
    per_stage = defaultdict(list)
    per_input = defaultdict(list)
    for trace in data['traces'][WARMUP:]:
        first = {}
        for event in trace['events']:
            node = event.get('node')
            if node is not None:
                first.setdefault((node, event['event']), int(event['atUs']))
        nodes = {node for node, _ in first}
        totals = defaultdict(int)
        for node in nodes:
            for name, (start, end) in SEGMENTS.items():
                if (node, start) in first and (node, end) in first:
                    value = first[(node, end)] - first[(node, start)]
                    per_stage[name].append(value)
                    totals[name] += value
        for name, value in totals.items():
            per_input[name].append(value / 1000)
    return {
        'directory': directory.name,
        'report': reports[0].name,
        'reportSha256': hashlib.sha256(reports[0].read_bytes()).hexdigest(),
        'adapterFastPath': manifest.get('adapterFastPath'),
        'flags': {name: manifest.get(name) for name in FLAGS},
        'cases': [{'name': c['name'], 'exitCode': c.get('exitCode'), 'checksPassed': c.get('checksPassed'),
                   'missingProcessMemoryReads': c.get('missingProcessMemoryReads')}
                  for c in manifest['cases']],
        'resultMs': quantiles(result_ms),
        'perStageUs': {k: quantiles(v) for k, v in per_stage.items()},
        'perInputMs': {k: quantiles(v) for k, v in per_input.items()},
    }


def main():
    output = Path(sys.argv[1])
    trials = []
    for spec in sys.argv[2:]:
        path, arm = spec.rsplit('=', 1)
        summary = trial(Path(path))
        summary['arm'] = arm
        if any(not isinstance(value, bool) for value in summary['flags'].values()):
            raise SystemExit(f'{path}: manifest does not record every compared flag: {summary["flags"]}')
        if not summary['cases'] or any(c['exitCode'] != 0 or c['checksPassed'] is not True
                                       for c in summary['cases']):
            raise SystemExit(f'{path}: a case failed; no performance summary is produced')
        trials.append(summary)
    flags_by_arm = {}
    for summary in trials:
        flags = tuple(sorted(summary['flags'].items()))
        if flags_by_arm.setdefault(summary['arm'], flags) != flags:
            raise SystemExit(f'arm {summary["arm"]} mixes runtime flags')
    if len(set(flags_by_arm.values())) != len(flags_by_arm):
        raise SystemExit('two arms ran with identical runtime flags')
    arms = {}
    for arm in sorted({t['arm'] for t in trials}):
        chosen = [t for t in trials if t['arm'] == arm]
        arms[arm] = {
            'flags': dict(flags_by_arm[arm]),
            'trials': len(chosen),
            'resultMsP50ByTrial': [t['resultMs']['p50'] for t in chosen],
            'resultMsP95ByTrial': [t['resultMs']['p95'] for t in chosen],
            'perStageP50UsByTrial': {k: [t['perStageUs'][k]['p50'] for t in chosen if t['perStageUs'].get(k)]
                                     for k in SEGMENTS},
        }
    output.write_text(json.dumps({'issue': 216, 'order': [t['arm'] for t in trials],
                                  'arms': arms, 'trials': trials}, indent=2), encoding='utf-8')
    for arm, summary in arms.items():
        print(arm, 'result p50', summary['resultMsP50ByTrial'], 'p95', summary['resultMsP95ByTrial'])
        for name, values in summary['perStageP50UsByTrial'].items():
            print(f'  {name:24} {values}')


if __name__ == '__main__':
    main()
