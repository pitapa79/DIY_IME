import assert from "node:assert/strict";
import { test } from "node:test";
import { captureRunKey, decodeCoreHostCapture } from "./decode-core-host-capture.mjs";
import { measureCoreResidentSpans } from "./measure-core-resident-spans.mjs";

const origin = 10_000_000_000_000_000n;
const key = { sessionEpoch: "a".repeat(32), planVersion: "1", runId: "2",
  deliveryGeneration: "3", inputRevision: "18446744073709551615" };

function fixture(change = () => {}) {
  const payload = Buffer.alloc(88);
  payload.write(key.sessionEpoch, "ascii");
  for (const [offset, value] of [[32, 1n], [40, 2n], [48, 3n], [56, BigInt(key.inputRevision)],
    [64, origin + 20n], [72, origin + 30n]]) payload.writeBigUInt64LE(value, offset);
  payload[80] = 1;
  change(payload);
  return `host 90 10000000 ${origin}
lifetime 5 5 1
lifetime 5 50 0
switch 10 0 2 5
switch 60 0 5 2
core 5 32 1 ${payload.toString("hex")}
`;
}

test("associate a private marker with its owned thread and preserve the full RunKey", () => {
  const evidence = decodeCoreHostCapture(fixture(), 90);
  assert.deepEqual(measureCoreResidentSpans(evidence), [{
    runKey: captureRunKey(key), owner: "admission", wallTicks: 10, residentTicks: 10, offCpuTicks: 0,
  }]);
});

test("reject wrong process, missing or ambiguous thread lifetime, and invalid marker data", () => {
  assert.throws(() => decodeCoreHostCapture(fixture(), 91), /capture PID/);
  assert.throws(() => decodeCoreHostCapture(fixture().replace("lifetime 5 50 0\n", ""), 90), /missing Host/);
  assert.throws(() => decodeCoreHostCapture(fixture().replace("lifetime 5 50 0", "lifetime 5 50 0\nlifetime 5 55 0"), 90), /ambiguous measured Host/);
  assert.throws(() => decodeCoreHostCapture(fixture(payload => { payload[81] = 1; }), 90), /invalid Core span flags/);
  assert.throws(() => decodeCoreHostCapture(fixture().replace("core 5 32", "core 5 25"), 90), /invalid Core marker bounds/);
});

test("unmeasured thread ID reuse does not invalidate measured lifetimes", () => {
  const evidence = decodeCoreHostCapture(fixture() + "lifetime 8 30 1\nlifetime 8 40 0\n"
    + "lifetime 8 50 1\nlifetime 8 60 0\n", 90);
  assert.deepEqual(evidence.threads, [{ tid: 5, start: 5, end: 50 }]);
  assert.equal(measureCoreResidentSpans(evidence)[0].residentTicks, 10);
});

test("decode the owner-side worker thread launch as a separate phase", () => {
  const evidence = decodeCoreHostCapture(fixture().replace("core 5 32 1 ", "core 5 32 6 "), 90);
  const [launch] = measureCoreResidentSpans(evidence);
  assert.equal(launch.owner, "worker-thread-launch");
  assert.equal(launch.runKey, captureRunKey(key));
});
