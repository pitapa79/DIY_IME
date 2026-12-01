// Read the private compiler-runner pipe. Persist only analyzed results.
import assert from "node:assert/strict";

const phases = ["admission", "dispatch", "completion-prepare", "completion-commit", "result", "worker-thread-launch"];

export function captureRunKey(key) {
  return [key.sessionEpoch, key.planVersion, key.runId, key.deliveryGeneration, key.inputRevision ?? "-"].join("/");
}

export function decodeCoreHostCapture(output, hostPid) {
  const [header, ...lines] = output.trim().split(/\r?\n/);
  const [tag, pid, frequency, clockOrigin] = header.split(" ");
  assert.equal(tag, "host");
  assert.equal(tick(pid), hostPid, "capture PID does not match the launched Host");
  assert(/^\d+$/.test(clockOrigin), "missing QPC origin");
  const origin = BigInt(clockOrigin);
  const lifetimes = new Map();
  const switches = [];
  const spans = [];
  for (const line of lines) {
    const [kind, ...fields] = line.split(" ");
    if (kind === "lifetime") {
      assert.equal(fields.length, 3);
      const [tid, time, start] = fields.map(tick);
      const lifetime = lifetimes.get(tid) ?? { tid, starts: [], ends: [] };
      assert(start === 0 || start === 1, "unknown lifetime event");
      (start === 1 ? lifetime.starts : lifetime.ends).push(time);
      lifetimes.set(tid, lifetime);
    } else if (kind === "switch") {
      assert.equal(fields.length, 4);
      const [time, cpu, from, to] = fields.map(tick);
      switches.push({ time, cpu, from, to });
    } else {
      assert.equal(kind, "core", "unknown collector row");
      assert.equal(fields.length, 4);
      const [tid, written, phase] = fields.slice(0, 3).map(tick);
      spans.push(decodeSpan(fields[3], tid, written, phases[phase - 1], origin));
    }
  }
  const threads = [...new Set(spans.map(span => span.tid))].map(tid => {
    const lifetime = lifetimes.get(tid);
    assert(lifetime?.starts.length && lifetime.ends.length, "missing Host thread lifetime");
    assert(lifetime.starts.length === 1 && lifetime.ends.length === 1, "ambiguous measured Host thread lifetime");
    return { tid, start: lifetime.starts[0], end: lifetime.ends[0] };
  });
  // The native collector rejects all nonzero or unreadable session loss counters.
  return { frequency: tick(frequency), trace: { eventsLost: 0, buffersLost: 0 }, threads, switches, spans };
}

function decodeSpan(hex, tid, written, owner, origin) {
  assert(owner && /^[a-f0-9]{176}$/.test(hex), "invalid Core span record");
  const payload = Buffer.from(hex, "hex");
  const epoch = payload.toString("ascii", 0, 32);
  assert(/^[a-f0-9]{32}$/.test(epoch) && payload.subarray(0, 32).equals(Buffer.from(epoch)),
    "invalid Core session epoch");
  const [plan, run, generation, revision] = [32, 40, 48, 56].map(offset => payload.readBigUInt64LE(offset));
  assert(plan && run && generation, "missing Core RunKey field");
  const revisionPresent = payload[80];
  assert((revisionPresent === 1 || revisionPresent === 0 && revision === 0n)
    && payload.subarray(81).every(byte => byte === 0), "invalid Core span flags");
  const [start, end] = [64, 72].map(offset => tick(String(payload.readBigInt64LE(offset) - origin)));
  assert(start < end && end <= written, "invalid Core marker bounds");
  const runKey = [epoch, plan, run, generation, revisionPresent ? revision : "-"].join("/");
  return { tid, start, end, owner, runKey };
}

function tick(text) {
  assert(/^\d+$/.test(text), "invalid trace integer");
  const value = Number(text);
  assert(Number.isSafeInteger(value), "trace integer outside safe range");
  return value;
}
