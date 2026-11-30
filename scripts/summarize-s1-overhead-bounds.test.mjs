import assert from 'node:assert/strict';
import {test} from 'node:test';
import {inputBounds, summarizeBounds} from './summarize-s1-overhead-bounds.mjs';

const key = {sessionEpoch: 'epoch', planVersion: '3', runId: '9', deliveryGeneration: '4', inputRevision: 2};
const correct = {key, outcome: 'correct', resultMs: 8.5};
const call = {key, nodeId: 'stage1', status: 'paired', nodeMs: 4.601, guestApiMs: 0.6};

test('cold results only establish a lower bound and subtract the entire guest envelope', () => {
  const [warm] = inputBounds(correct, {rows: [call]}, ['stage1'], true);
  assert(Math.abs(warm.lowerMs - 4) < 1e-12);
  assert.equal(warm.upperMs, 8.5);
  const [cold] = inputBounds(correct, {rows: [call]}, ['stage1'], false);
  assert.equal(cold.lowerMs, warm.lowerMs);
  assert.equal(cold.upperMs, null);
});

test('duplicate, inconsistent, superseded and stale Generation evidence leaves gaps', () => {
  for (const [attempt, rows] of [
    [correct, [call, call]], [correct, [{...call, guestApiMs: 5}]],
    [{...correct, outcome: 'superseded'}, [call]],
    [correct, [{...call, key: {...key, deliveryGeneration: '3'}}]],
    [{...correct, key: {}}, [{...call, key: {}}]],
  ]) assert.deepEqual(inputBounds(attempt, {rows}, ['stage1'], true),
    [{nodeId: 'stage1', lowerMs: null, upperMs: null}]);
});

test('quantile bounds retain planned samples when either side is unobserved', () => {
  const rows = [...Array.from({length: 19}, (_, i) => ({lowerMs: i, upperMs: i + 2})),
    {lowerMs: null, upperMs: null}];
  const result = summarizeBounds(rows);
  assert.equal(result.opportunities, 20);
  assert.equal(result.missingLower, 1);
  assert.deepEqual(result.stats.p95, {lowerMs: 17, upperMs: 20});
  assert.deepEqual(result.stats.p99, {lowerMs: 18, upperMs: null});
  assert.equal(result.thresholds.p95Below10Ms, 'above-target');
  assert.equal(result.thresholds.p99Below20Ms, 'undetermined');
});
