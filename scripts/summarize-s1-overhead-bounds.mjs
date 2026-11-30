// Offline audit of hashed, synthetic S1 serial-fixture artifacts.
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {existsSync, readFileSync, readdirSync} from 'node:fs';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';

const keyFields = ['sessionEpoch', 'planVersion', 'runId', 'deliveryGeneration', 'inputRevision'];
const sameInput = (first, second) => first && second && keyFields.every(
  field => Object.hasOwn(first, field) && Object.hasOwn(second, field) && first[field] === second[field]);
const validMs = value => Number.isFinite(value) && value >= 0;

export function inputBounds(attempt, pairing, ids, readyBeforeInput) {
  return ids.map(nodeId => {
    if (attempt?.outcome !== 'correct' || !attempt.key) return {nodeId, lowerMs: null, upperMs: null};
    const matches = (pairing?.rows ?? []).filter(row =>
      row.nodeId === nodeId && sameInput(row.key, attempt.key));
    const [call] = matches;
    if (pairing?.correlationError || matches.length !== 1 || call.status !== 'paired'
        || !validMs(call.guestApiMs) || !validMs(call.nodeMs)) {
      return {nodeId, lowerMs: null, upperMs: null};
    }
    if (call.guestApiMs > call.nodeMs + 0.001) return {nodeId, lowerMs: null, upperMs: null};
    // Only the prepared-input path is fully contained by the input stopwatch.
    // A cold burst can start a Worker before the latest input is offered.
    const upperMs = readyBeforeInput && validMs(attempt.resultMs) ? attempt.resultMs : null;
    // Remove the entire guest API interval, including any SDK or wait time
    // within it. This leaves only a lower bound on the measured callback's
    // framework cost. Allow for the resolution of the Core trace endpoints.
    const lowerMs = Math.max(0, call.nodeMs - call.guestApiMs - 0.001);
    if (upperMs !== null) assert(lowerMs <= upperMs, 'callback exceeds its enclosing input interval');
    return {nodeId, lowerMs, upperMs};
  });
}

export function summarizeBounds(rows) {
  const lower = rows.flatMap(row => row.lowerMs ?? []).sort((a, b) => a - b);
  const upper = rows.flatMap(row => row.upperMs ?? []).sort((a, b) => a - b);
  const missingLower = rows.length - lower.length;
  const stats = Object.fromEntries([50, 95, 99, 100].map(percentile => {
    const rank = Math.ceil(rows.length * percentile / 100);
    return [percentile === 100 ? 'max' : `p${percentile}`,
      {lowerMs: lower[rank - missingLower - 1] ?? null, upperMs: upper[rank - 1] ?? null}];
  }));
  const target = (bound, limit) => bound.lowerMs !== null && bound.lowerMs >= limit ? 'above-target'
    : bound.upperMs !== null && bound.upperMs < limit ? 'below-target-in-observed-fixture' : 'undetermined';
  return {opportunities: rows.length, lowerObserved: lower.length, upperObserved: upper.length,
    missingLower, missingUpper: rows.length - upper.length,
    stats, thresholds: {p95Below10Ms: target(stats.p95, 10), p99Below20Ms: target(stats.p99, 20)}};
}

function analyzeDirectory(directory) {
  const manifest = JSON.parse(readFileSync(join(directory, 'manifest.json'), 'utf8'));
  const read = name => {
    const bytes = readFileSync(join(directory, name));
    assert.equal(createHash('sha256').update(bytes).digest('hex'), manifest.evidenceFiles[name], name);
    return JSON.parse(bytes);
  };
  const applies = spec => spec.mode === 'separate' && spec.layout === 'serial' && spec.timing
    && ['warm', 'cold-paced'].includes(spec.cadence);
  const plannedInputs = spec => spec.cadence === 'warm' ? spec.samples + 1 : 1;
  const cases = [];
  for (const entry of manifest.cases) {
    const {name, spec} = entry;
    if (!applies(spec)) continue;
    if (!Object.hasOwn(manifest.evidenceFiles, `${name}.json`)) {
      cases.push({name, outcome: 'report-missing', plannedInputs: plannedInputs(spec),
        nodesPerInput: spec.count});
      continue;
    }
    const report = read(`${name}.json`);
    assert.equal(report.syntheticOnly, true);
    assert.equal(report.sourceCommit, manifest.sourceCommit);
    assert.equal(report.runtimeBuildSourceCommit, manifest.sourceCommit);
    const binaryNames = ['host', 'manager', 'worker', 'dll'];
    const expectedBinaries = Object.values(manifest.bundleFiles).slice(0, binaryNames.length);
    assert.deepEqual(binaryNames.map(name => report.binaries[name]), expectedBinaries);
    assert.equal(report.executedIds.length, spec.count);
    const job = Object.hasOwn(manifest.evidenceFiles, `${name}.job.json`) ? read(`${name}.job.json`) : null;
    const evidence = {name, machine: report.machine, binaries: report.binaries, nodesPerInput: spec.count,
      checksPassed: entry.checksPassed === true, reportComplete: report.completed === true,
      memoryGaps: job?.missingProcessMemoryReads ?? null,
      physicallyCleaned: job?.allDescendantsExited === true && report.workspaceAfterHostExit?.length === 0};
    if (spec.cadence === 'warm') {
      const attempts = new Map((report.warmAttempts ?? []).map(attempt => [attempt.sample, attempt]));
      const pairs = new Map((report.sameCall ?? []).map(pair => [pair.sample, pair]));
      assert.equal(attempts.size, report.warmAttempts?.length ?? 0, 'duplicate sampled input');
      assert.equal(pairs.size, report.sameCall?.length ?? 0, 'duplicate pairing for one sample');
      const rows = sample => inputBounds(attempts.get(sample), pairs.get(sample),
        report.executedIds, report.readinessBarrierUsed === true);
      cases.push({...evidence, plannedInputs: plannedInputs(spec), inputDenominator: report.warmInputDenominators ?? null,
        firstAfterPreparation: summarizeBounds(rows(0)),
        subsequent: summarizeBounds(Array.from({length: spec.samples}, (_, index) => index + 1).flatMap(rows))});
    } else {
      const burst = report.pacedRounds?.find(round => round.round === 0 && round.intervalMs === 20);
      const latest = burst?.attempts.at(-1);
      // A partial round cannot establish which issued input was the last planned one.
      const accepted = burst?.counts?.notAttempted === 0 ? latest : undefined;
      cases.push({...evidence, plannedInputs: 1, firstBurstDenominator: burst?.counts ?? null,
        first20msBurstLatest: summarizeBounds(inputBounds(accepted, burst?.sameCall, report.executedIds, false))});
    }
  }
  const attemptedNames = new Set(manifest.cases.map(entry => entry.plannedName));
  for (const spec of manifest.plannedCases) {
    if (applies(spec) && !attemptedNames.has(spec.name)) cases.push({name: spec.name,
      outcome: 'not-run', plannedInputs: plannedInputs(spec), nodesPerInput: spec.count});
  }
  return {directory, source: manifest.sourceCommit, manifestComplete: manifest.complete, cases};
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [root] = process.argv.slice(2);
  assert(root, 'usage: node summarize-s1-overhead-bounds.mjs ARTIFACT_DIRECTORY');
  const paths = existsSync(join(root, 'manifest.json')) ? [root] : readdirSync(root, {withFileTypes: true})
    .filter(entry => entry.isDirectory()).map(entry => join(root, entry.name));
  assert(paths.length, 'no artifact manifests');
  console.log(JSON.stringify(paths.map(analyzeDirectory), null, 2));
}
