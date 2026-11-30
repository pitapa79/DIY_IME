import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { join, win32 } from "node:path";
import { summarize } from "./benchmark-windows-application.mjs";
import { captureRunKey } from "./decode-core-host-capture.mjs";

const [directory] = process.argv.slice(2);
assert(directory, "usage: node summarize-core-host-experiment.mjs ARTIFACT_DIRECTORY");
const read = name => JSON.parse(readFileSync(join(directory, name), "utf8"));
const manifest = read("manifest.json");
assert.equal(manifest.suite, "core-scheduler");
assert.equal(manifest.syntheticOnly, true);
const hashes = new Map(manifest.files.map(file => [win32.basename(file.path), file.sha256]));
const stats = values => values.length ? summarize(values) : null;
const arms = [false, true, true, false];
const expected = [1, 4, 20].flatMap(count =>
  [false, true].flatMap(compiled => arms.map(capture => ({ count, compiled, capture }))));
assert(manifest.cases.length <= expected.length);
let identity;

function verified(name) {
  const bytes = readFileSync(join(directory, name));
  assert.equal(createHash("sha256").update(bytes).digest("hex"), hashes.get(name), `hash mismatch: ${name}`);
  return JSON.parse(bytes);
}

const trials = expected.map(({ count, compiled, capture }, index) => {
  const entry = manifest.cases[index];
  const trial = { index, count, compiled, capture, plannedInputs: 4 };
  if (!entry) return { ...trial, outcome: "not-run" };
  assert.deepEqual([entry.count, entry.retainedCompiled, entry.schedulerCapture], [count, compiled, capture]);
  const reportName = `${entry.name}.json`;
  const jobName = `${entry.name}.job.json`;
  if (!existsSync(join(directory, reportName))) return { ...trial, outcome: "missing-report" };
  const report = verified(reportName);
  const job = existsSync(join(directory, jobName)) ? verified(jobName) : null;
  assert.equal(report.sourceCommit, manifest.source);
  assert.equal(report.runtimeBuildSourceCommit, manifest.source);
  const actualIdentity = { machine: report.machine, binaries: report.binaries };
  identity ??= actualIdentity;
  assert.deepEqual(actualIdentity, identity, "comparison changed runner or binaries");
  const accepted = report.warmAttempts.filter(attempt => attempt.outcome === "correct");
  const warm = accepted.filter(attempt => attempt.sample > 0);
  const summary = {
    ...trial, outcome: entry.exitCode === 0 && report.completed ? "completed" : "failed",
    failure: report.failure?.message ?? null, inputDenominator: report.warmInputDenominators ?? null,
    coldResponseMs: accepted.find(attempt => attempt.sample === 0)?.resultMs ?? null,
    warmResponseMs: stats(warm.map(attempt => attempt.resultMs)),
    jobCleanup: job?.allDescendantsExited ?? null,
    missingMemoryReads: job?.missingProcessMemoryReads ?? null,
  };
  if (!capture) {
    assert.equal(report.coreScheduler, undefined, "trace-off trial captured scheduler evidence");
    return summary;
  }
  const captureResult = report.coreScheduler;
  if (!captureResult) return { ...summary, capturedCoreInputs: 0, partialCoreMs: null };
  assert(Number.isSafeInteger(captureResult.frequency) && captureResult.frequency > 0);
  const runs = new Map(captureResult.runs.map(run => [run.runKey, run]));
  assert.equal(runs.size, captureResult.runs.length);
  assert.equal(runs.size, accepted.length, "Core evidence must cover the verified-input denominator");
  const measured = [];
  for (const input of accepted) {
    const run = runs.get(captureRunKey(input.key));
    assert(run, "missing run identifier");
    if (!run.complete || input.sample === 0) continue;
    const { admission, result } = run.phases;
    assert(admission.observed === 1 && result.observed === 1);
    measured.push((admission.residentTicks + result.residentTicks) * 1000 / captureResult.frequency);
  }
  return { ...summary, capturedCoreInputs: captureResult.runs.filter(run => run.complete).length,
    partialCoreMs: stats(measured), intermediateSpansObserved: captureResult.intermediate.length };
});

console.log(JSON.stringify({ source: manifest.source, identity, scope: "admission and result Core resident time only",
  manifestComplete: manifest.complete, trials }, null, 2));
