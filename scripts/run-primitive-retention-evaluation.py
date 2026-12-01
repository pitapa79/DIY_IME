"""Bounded real-Host evidence; default policy and existing CI gates stay intact."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

parser = argparse.ArgumentParser()
parser.add_argument('bundle', type=Path)
parser.add_argument('output', type=Path)
parser.add_argument('suite', choices=['comparison', 'safety', 'recovery', 'recovery-phases',
                                     'timing', 'startup', 'core-scheduler', 'core-dispatch', 'core-launcher'])
parser.add_argument('--scheduler-host', type=Path)
parser.add_argument('--scheduler-collector', type=Path)
parser.add_argument('--baseline-host', type=Path)
parser.add_argument('--baseline-sha')
args = parser.parse_args()
if args.suite in ['core-scheduler', 'core-launcher']:
    if not args.scheduler_host or not args.scheduler_collector:
        parser.error('Core timing requires the private Host and collector')
    scheduler_host = args.scheduler_host.resolve(strict=True)
    scheduler_collector = args.scheduler_collector.resolve(strict=True)
elif args.scheduler_host or args.scheduler_collector:
    parser.error('scheduler arguments require core-scheduler or core-launcher')
if args.suite == 'core-dispatch':
    if (not args.baseline_host or not args.baseline_sha or len(args.baseline_sha) != 40
            or any(ch not in '0123456789abcdef' for ch in args.baseline_sha)):
        parser.error('core-dispatch requires a baseline Host and full commit')
    baseline_host = args.baseline_host.resolve(strict=True)
elif args.baseline_host or args.baseline_sha:
    parser.error('baseline arguments require core-dispatch')
repo = Path(__file__).resolve().parent.parent
bundle = args.bundle.resolve(strict=True)
output = args.output.resolve()
output.mkdir(parents=True, exist_ok=False)
node = shutil.which('node')
assert node, 'Node runtime required'
binaries = [bundle/'bin/diy-ime2-external-host.exe', bundle/'bin/diy-ime2-node-manager.exe',
            bundle/'bin/diy-ime2-wasm-worker.exe', bundle/'runtime/wasmtime.dll']
if args.suite in ['core-scheduler', 'core-launcher']:
    binaries[0] = scheduler_host
official = bundle/'official'
assert all(p.is_file() for p in binaries) and official.is_dir()
controls = ['INHERITED_CODE_ACL', 'VERIFIED_RUNTIME_FILE', 'OVERLAP_WORKER_CLEANUP',
            'COMPILED_JIT', 'POOLED_JIT', 'JIT_STREAM_MODULE', 'NEUTRAL_JIT_POOL',
            'NEUTRAL_CODE_CACHE', 'NEUTRAL_CODE_MAPPING']
env = {k: v for k, v in os.environ.items() if not k.startswith('DIY_EXPERIMENT_')}
env.update({'DIY_EXPERIMENT_'+k: '1' for k in controls})
env['DIY_PRIMITIVE_PYTHON'] = sys.executable
env['DIY_EXPERIMENT_HOST_TRACE_LOSS_AUDIT'] = '1'
env['DIY_PRIMITIVE_SAMPLE_DELIVERY_CHECK'] = '1'
cases = []
timing_controls = []
startup_limits = []
scheduler_controls = []
dispatch_controls = []
launcher_controls = []
if args.suite == 'core-dispatch':
    env.pop('DIY_PRIMITIVE_CORE_SCHEDULER_COLLECTOR', None)
    for compiled in [False, True]:
        for candidate in [False, True, True, False]:
            cases.append(('separate', 20, 30, 'identity', 'warm'))
            dispatch_controls.append((compiled, candidate))
elif args.suite == 'core-scheduler':
    env.pop('DIY_PRIMITIVE_CORE_SCHEDULER_COLLECTOR', None)
    for count in [1, 4, 20]:
        for compiled in [False, True]:
            for capture in [False, True, True, False]:
                cases.append(('separate', count, 3, 'identity', 'warm'))
                scheduler_controls.append((compiled, capture))
elif args.suite == 'core-launcher':
    for compiled, capture in [(False, False), (True, False), (True, True)]:
        for reuse in [False, True, True, False]:
            cases.append(('separate', 20, 3 if capture else 30, 'identity', 'warm'))
            scheduler_controls.append((compiled, capture))
            launcher_controls.append(reuse)
    for reuse in [False, True]:
        cases.append(('separate', 20, 1, 'identity', 'safety'))
        scheduler_controls.append((True, False))
        launcher_controls.append(reuse)
    for reuse in [False, True, True, False]:
        cases.append(('separate', 20, 5, 'identity', 'paced'))
        scheduler_controls.append((True, False))
        launcher_controls.append(reuse)
elif args.suite == 'comparison':
    for count in [1, 4]:
        cases.extend((mode, count, 3, 'identity', 'warm') for mode in ['0', 'separate', 'grouped'])
    for shape, samples in [('identity', 30), ('mixed', 20)]:
        cases.extend((mode, 20, samples, shape, 'warm')
                     for mode in ['0', 'separate', 'grouped', 'grouped', 'separate', '0'])
elif args.suite == 'safety':
    for mode in ['separate', 'grouped']:
        cases.append((mode, 20, 1, 'identity', 'safety'))
        cases.append((mode, 20, 5, 'mixed', 'paced'))
elif args.suite == 'recovery':
    # Four adjacent trials per condition, raw/compiled/compiled/raw.
    for count in [1, 4, 20]:
        for shape in (['identity', 'mixed'] if count == 20 else ['identity']):
            for cadence, samples in [('warm', 30), ('paced', 5)]:
                cases.extend(('separate', count, samples, shape, cadence) for _ in range(4))
    cases.extend(('separate', 20, 1, 'identity', 'safety') for _ in range(4))
elif args.suite == 'recovery-phases':
    for compiled in [False, True, True, False] * 2:
        cases.append(('separate', 20, 1, 'identity', 'safety'))
        timing_controls.append((compiled, True))
elif args.suite == 'timing':
    def timing_cases(count, samples, shape, cadence, compiled_modes=(False, True)):
        for compiled in compiled_modes:
            for measured in [False, True, True, False]:
                cases.append(('separate', count, samples, shape, cadence))
                timing_controls.append((compiled, measured))
    for count in [1, 4, 20]:
        timing_cases(count, 30, 'identity', 'warm')
    timing_cases(20, 5, 'mixed', 'paced')
    timing_cases(20, 5, 'identity', 'cold-paced')
    timing_cases(20, 1, 'identity', 'cold', (True,))
    for compiled in [False, True]:
        cases.append(('separate', 20, 1, 'identity', 'safety'))
        timing_controls.append((compiled, True))
    assert len(cases) == len(timing_controls) == 46
else:
    # Verify refusal before longer comparisons can fail on diagnostic loss.
    for limit in [2, 4]:
        cases.append(('separate', 1, 1, 'identity', 'startup-refusal'))
        startup_limits.append(limit)
    for count in [1, 4, 20]:
        for limit in [1, 2, 4]:
            cases.append(('separate', count, 1, 'identity', 'cold'))
            startup_limits.append(limit)
    for limit in [1, 2, 4]:
        cases.append(('separate', 20, 5, 'identity', 'cold-paced'))
        startup_limits.append(limit)
    for limit in [2, 4]:
        cases.append(('separate', 20, 1, 'identity', 'safety'))
        startup_limits.append(limit)
    assert len(cases) == len(startup_limits) == 16

manifest = {'source': os.environ.get('GITHUB_SHA'), 'suite': args.suite,
            'syntheticOnly': True, 'cases': [], 'complete': False}
if launcher_controls:
    manifest['plannedCaseCount'] = len(cases)
def save():
    files = [*binaries, official/'official.wasm', Path(node),
             *sorted((repo/'scripts').glob('*primitive*'))]
    files.extend(sorted((repo/'scripts').glob('analyze-retained-*.mjs')))
    if args.suite == 'core-dispatch':
        files.append(baseline_host)
    if scheduler_controls:
        files.extend([scheduler_collector, repo/'scripts/core-scheduler-calibration.cpp',
                      repo/'scripts/capture-core-host.mjs',
                      repo/'scripts/decode-core-host-capture.mjs',
                      repo/'scripts/measure-core-resident-spans.mjs'])
    files.extend([repo/'scripts/host-input-scenarios.mjs', repo/'scripts/host-input-intervals.test.mjs',
                  repo/'scripts/private-sample-delivery.mjs', repo/'scripts/private-sample-delivery.test.mjs',
                  repo/'scripts/terminate-owned-retention-worker.py', repo/'editor/src/executionTrace.ts'])
    files.extend(sorted(output.glob('*.json')))
    files.extend(sorted(output.glob('*.log')))
    manifest['files'] = [{'path': str(p), 'sha256': hashlib.sha256(p.read_bytes()).hexdigest()}
                         for p in files if p.is_file() and p.name != 'manifest.json']
    (output/'manifest.json').write_text(json.dumps(manifest, indent=2), encoding='utf-8')
try:
    for index, (mode, count, samples, shape, cadence) in enumerate(cases):
        name = f'{index:02}-{mode}-{count}-{shape}-{cadence}'
        env['DIY_EXPERIMENT_REVIEWED_PRIMITIVE_RETENTION'] = mode
        env['DIY_EXPERIMENT_PREPARED_JIT'] = 'all' if mode == '0' else '0'
        compiled, measured = timing_controls[index] if timing_controls else (
            args.suite == 'startup' or args.suite == 'recovery' and index % 4 in [1, 2], args.suite == 'startup')
        capture = False
        case_binaries = binaries
        if dispatch_controls:
            compiled, candidate = dispatch_controls[index]
            case_binaries = binaries if candidate else [baseline_host, *binaries[1:]]
            env['DIY_MEASUREMENT_BUILD_SOURCE_SHA'] = manifest['source'] if candidate else args.baseline_sha
        if scheduler_controls:
            compiled, capture = scheduler_controls[index]
            if capture:
                env['DIY_EXPERIMENT_CORE_SCHEDULER_PROBE'] = '1'
                env['DIY_PRIMITIVE_CORE_SCHEDULER_COLLECTOR'] = str(scheduler_collector)
            else:
                env.pop('DIY_EXPERIMENT_CORE_SCHEDULER_PROBE', None)
                env.pop('DIY_PRIMITIVE_CORE_SCHEDULER_COLLECTOR', None)
        if launcher_controls:
            env['DIY_EXPERIMENT_CORE_REUSE_LAUNCHER'] = '1' if launcher_controls[index] else '0'
        startup_limit = startup_limits[index] if args.suite == 'startup' else 1
        env['DIY_EXPERIMENT_RETAINED_STARTUP_PARALLELISM'] = str(startup_limit)
        env['DIY_EXPERIMENT_RETAINED_COMPILED_JIT'] = '1' if compiled else '0'
        env['DIY_EXPERIMENT_RETAINED_TIMING'] = '1' if measured else '0'
        if args.suite == 'recovery-phases':
            env['DIY_EXPERIMENT_RETAINED_NATIVE_STARTUP_TIMING'] = '1'
            env['DIY_EXPERIMENT_RETAINED_NATIVE_RAW_STARTUP_TIMING'] = '1'
        if cadence == 'startup-refusal':
            env['DIY_EXPERIMENT_COMPILED_JIT'] = '0'
        else:
            env['DIY_EXPERIMENT_COMPILED_JIT'] = '1'
        env['DIY_PRIMITIVE_COMPARE_TIMING'] = '1' if args.suite in ['timing', 'startup'] else '0'
        env['DIY_PRIMITIVE_RETENTION_REPORT'] = str(output/(name+'.json'))
        command = [sys.executable, 'scripts/measure-primitive-retention-job.py', '--command',
                   str(output/(name+'.job.json')), node, 'scripts/benchmark-primitive-retention.mjs',
                   *map(str, case_binaries), str(official), str(count), str(samples), shape, cadence]
        case = dict(name=name, mode=mode, count=count, samples=samples, shape=shape, cadence=cadence,
                    retainedCompiled=compiled, retainedTiming=measured, startupParallelism=startup_limit)
        if scheduler_controls:
            case['schedulerCapture'] = capture
        if launcher_controls:
            case['launcherReuse'] = launcher_controls[index]
        if dispatch_controls:
            case['hostBuildSource'] = env['DIY_MEASUREMENT_BUILD_SOURCE_SHA']
            case['hostVariant'] = 'candidate' if candidate else 'baseline'
        manifest['cases'].append(case)
        save()
        print(name, flush=True)
        with (output/(name+'.log')).open('x', encoding='utf-8') as log:
            result = subprocess.run(command, cwd=repo, env=env, stdout=log, stderr=log, timeout=330)
        case['exitCode'] = result.returncode
        if launcher_controls:
            report = json.loads((output/(name+'.json')).read_text(encoding='utf-8-sig'))
            job = json.loads((output/(name+'.job.json')).read_text(encoding='utf-8-sig'))
            assert report['sourceCommit'] == report['runtimeBuildSourceCommit'] == manifest['source']
            assert report['binaries'] == dict(zip(('host', 'manager', 'worker', 'dll'), (
                hashlib.sha256(path.read_bytes()).hexdigest() for path in binaries)))
            assert report['requestedControls']['DIY_EXPERIMENT_CORE_REUSE_LAUNCHER'] == env['DIY_EXPERIMENT_CORE_REUSE_LAUNCHER']
            assert report['workspaceAfterHostExit'] == []
            assert job['allDescendantsExited'] and not job['timedOut']
            if report['completed']:
                if cadence == 'warm':
                    assert report['warmInputDenominators']['correct'] == samples + 1
                elif cadence == 'safety':
                    fence = report['workerFaultRecovery']['oldResultFence']
                    assert report['controlledCancellation']['passed']
                    assert fence == {'current': False, 'result': None} or fence.get('errorCode') in (
                        'run-unknown', 'result-gone')
                else:
                    rounds = report['pacedRounds']
                    assert len(rounds) == samples * 3
                    assert {(row['intervalMs'], row['round']) for row in rounds} == {
                        (interval, index) for interval in (None, 100, 20) for index in range(samples)}
                    for row in rounds:
                        counts = row['counts']
                        assert row['complete'] and row['latestInput']['outcome'] == 'correct'
                        assert counts['planned'] == counts['attempted'] == 7
                        assert counts['unresolvedAdmission'] == counts['physicalEndUnknown'] == 0
                        assert counts['physicalEndObserved'] == counts['admitted']
                        assert counts['failed'] == counts['unclassified'] == counts['expired'] == 0
                if job['missingProcessMemoryReads']:
                    # The sampler may exit zero after physical cleanup despite
                    # missing memory evidence. Keep the matched arms and fail
                    # the comparison at the end for either sampler exit code.
                    case['missingMemoryReads'] = job['missingProcessMemoryReads']
                    save()
                    continue
            if result.returncode == 0:
                assert report['completed'] and job['missingProcessMemoryReads'] == 0
        if result.returncode and scheduler_controls and capture:
            report_path = output/(name+'.json')
            job_path = output/(name+'.job.json')
            if report_path.is_file() and job_path.is_file():
                report = json.loads(report_path.read_text(encoding='utf-8-sig'))
                job = json.loads(job_path.read_text(encoding='utf-8-sig'))
                if (report.get('coreSchedulerCaptureFailure') and report.get('workspaceAfterHostExit') == []
                        and report.get('warmInputDenominators', {}).get('correct') == samples + 1
                        and job.get('allDescendantsExited') is True and job.get('timedOut') is False
                        and job.get('missingProcessMemoryReads') == 0):
                    case['schedulerCaptureFailure'] = report['coreSchedulerCaptureFailure']
                    save()
                    continue
        save()
        if result.returncode:
            raise SystemExit(result.returncode)
        if dispatch_controls:
            report = json.loads((output/(name+'.json')).read_text(encoding='utf-8-sig'))
            job = json.loads((output/(name+'.job.json')).read_text(encoding='utf-8-sig'))
            assert report['sourceCommit'] == manifest['source']
            assert report['runtimeBuildSourceCommit'] == case['hostBuildSource']
            assert report['binaries']['host'] == hashlib.sha256(case_binaries[0].read_bytes()).hexdigest()
            assert report['completed'] and report['workspaceAfterHostExit'] == []
            assert report['warmInputDenominators']['correct'] == samples + 1
            assert job['allDescendantsExited'] and not job['timedOut']
            assert job['missingProcessMemoryReads'] == 0
    if any(case.get('schedulerCaptureFailure') or case.get('missingMemoryReads') for case in manifest['cases']):
        raise SystemExit('One or more independent Core observations failed; evidence preserved')
    manifest['complete'] = True
finally:
    save()
