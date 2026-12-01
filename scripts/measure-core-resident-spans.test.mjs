import assert from "node:assert/strict";
import { test } from "node:test";
import { measureCoreResidentSpans, summarizeCoreResidentRuns } from "./measure-core-resident-spans.mjs";

const baseline = () => ({
  frequency: 10_000_000,
  trace: { eventsLost: 0, buffersLost: 0 },
  threads: [{ tid: 51, start: 80, end: 120_000 }],
  switches: [
    { time: 100, cpu: 0, from: 2, to: 51 },
    { time: 3_300, cpu: 0, from: 51, to: 2 },
    { time: 100_300, cpu: 1, from: 7, to: 51 },
    { time: 104_000, cpu: 1, from: 51, to: 7 },
  ],
  spans: [{ tid: 51, start: 300, end: 103_300, owner: "dispatch", runKey: "input-7" }],
});

test("keeps two submillisecond resident slices and an intervening wait across CPU migration", () => {
  assert.deepEqual(measureCoreResidentSpans(baseline()), [
    { owner: "dispatch", runKey: "input-7", wallTicks: 103_000, residentTicks: 6_000, offCpuTicks: 97_000 },
  ]);
});

test("intersects a continuous submillisecond span exactly", () => {
  const input = baseline();
  input.spans[0].end = 2_800;
  assert.equal(measureCoreResidentSpans(input)[0].residentTicks, 2_500);
  assert.equal(measureCoreResidentSpans(input)[0].offCpuTicks, 0);
});

test("accepts equal marker and switch ticks without double counting", () => {
  const input = baseline();
  input.spans[0].start = 3_300;
  input.spans[0].end = 100_300;
  assert.equal(measureCoreResidentSpans(input)[0].offCpuTicks, 97_000);
});

test("accepts the final switch-out after an owned thread's exit event", () => {
  const input = baseline();
  input.threads[0].end = 103_800;
  assert.equal(measureCoreResidentSpans(input)[0].residentTicks, 6_000);
});

test("keeps missing phases and entirely unobserved inputs in the denominator", () => {
  const results = summarizeCoreResidentRuns(baseline(), [
    { runKey: "input-7", expectedSpans: { dispatch: 1, result: 1 } },
    { runKey: "input-8", expectedSpans: { dispatch: 1 } },
  ]);
  assert.deepEqual(results, [
    { runKey: "input-7", complete: false, phases: {
      dispatch: { expected: 1, observed: 1, residentTicks: 6_000, offCpuTicks: 97_000 },
      result: { expected: 1, observed: 0, residentTicks: null, offCpuTicks: null },
    } },
    { runKey: "input-8", complete: false, phases: {
      dispatch: { expected: 1, observed: 0, residentTicks: null, offCpuTicks: null },
    } },
  ]);
});

test("adds disjoint observations of the same phase", () => {
  const input = baseline();
  input.spans.push({ ...input.spans[0], start: 103_300, end: 103_800 });
  const [result] = summarizeCoreResidentRuns(input, [
    { runKey: "input-7", expectedSpans: { dispatch: 2 } },
  ]);
  assert.equal(result.complete, true);
  assert.equal(result.phases.dispatch.residentTicks, 6_500);
});

test("an unknown dispatch denominator preserves observed CPU without implying completion", () => {
  const input = baseline();
  input.spans.push({ ...input.spans[0], start: 103_300, end: 103_800 });
  const [result] = summarizeCoreResidentRuns(input, [
    { runKey: "input-7", expectedSpans: { dispatch: null, "completion-commit": 2 } },
  ]);
  assert.equal(result.complete, false);
  assert.deepEqual(result.phases.dispatch, {
    expected: null, observed: 2, residentTicks: 6_500, offCpuTicks: 97_000,
  });
  assert.equal(result.phases["completion-commit"].residentTicks, null);
});

test("reports zero coverage without substituting a zero duration when all phase markers are missing", () => {
  const input = baseline();
  input.spans.length = 0;
  const [result] = summarizeCoreResidentRuns(input, [
    { runKey: "input-7", expectedSpans: { dispatch: 1 } },
  ]);
  assert.deepEqual(result.phases.dispatch, {
    expected: 1, observed: 0, residentTicks: null, offCpuTicks: null,
  });
  assert.equal(result.complete, false);
  input.trace.eventsLost = 1;
  assert.throws(() => summarizeCoreResidentRuns(input, [
    { runKey: "input-7", expectedSpans: { dispatch: 1 } },
  ]), /unverified scheduler trace/);
});

test("rejects nested spans before a run total can count the same ticks twice", () => {
  const input = baseline();
  input.spans.push({ ...input.spans[0], start: 400, end: 500, owner: "result" });
  assert.throws(() => summarizeCoreResidentRuns(input, [
    { runKey: "input-7", expectedSpans: { dispatch: 1, result: 1 } },
  ]), /overlapping measurement spans/);
});

test("rejects spans for unissued inputs", () => {
  assert.throws(() => summarizeCoreResidentRuns(baseline(), [
    { runKey: "input-8", expectedSpans: { dispatch: 1 } },
  ]), /unexpected measurement span/);
});

for (const [name, alter, message] of [
  ["empty evidence", x => { x.spans.length = 0; }, /missing measurement/],
  ["out-of-order migration", x => { x.switches[2].time = 3_299; }, /unsorted/],
  ["ETW loss", x => { x.trace.eventsLost = 1; }, /unverified/],
  ["unknown ETW loss", x => { delete x.trace.buffersLost; }, /unverified/],
  ["processor gap", x => { x.switches[1].from = 9; }, /discontinuous/],
  ["missing start", x => { x.switches.shift(); }, /unmatched/],
  ["missing end", x => { x.switches.pop(); }, /unclosed/],
  ["concurrent schedules", x => { x.switches.splice(1, 0, { time: 200, cpu: 1, from: 8, to: 51 }); }, /overlapping/],
  ["reused TID", x => { x.threads.push({ tid: 51, start: 130_000, end: 140_000 }); }, /ambiguous/],
  ["off-CPU marker", x => { x.spans[0].start = 3_301; }, /uncovered/],
  ["foreign marker", x => { x.spans[0].tid = 72; }, /unmatched/],
]) {
  test(`rejects ${name}`, () => {
    const input = baseline();
    alter(input);
    assert.throws(() => measureCoreResidentSpans(input), message);
  });
}
