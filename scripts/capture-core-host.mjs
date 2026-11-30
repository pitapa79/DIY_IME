import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { join } from "node:path";
import { captureRunKey, decodeCoreHostCapture } from "./decode-core-host-capture.mjs";
import { measureCoreResidentSpans, summarizeCoreResidentRuns } from "./measure-core-resident-spans.mjs";

export async function startCoreHostCapture(executable, directory) {
  assert(process.env.GITHUB_ACTIONS === "true" && process.env.RUNNER_ENVIRONMENT === "github-hosted",
    "Core scheduler capture requires a disposable GitHub-hosted runner");
  const child = spawn(executable, [join(directory, "scheduler.etl"), join(directory, "core.etl")], {
    windowsHide: true, stdio: ["pipe", "pipe", "pipe"],
  });
  const chunks = [];
  let size = 0;
  let ready = false;
  let failure;
  let nativeError = "";
  const elapsed = setTimeout(() => { failure = "capture deadline exceeded"; child.kill(); }, 45_000);
  const completed = new Promise(resolve => {
    child.on("error", error => { failure ??= error.message; });
    child.stdin.on("error", error => { failure ??= error.message; });
    child.on("close", code => { clearTimeout(elapsed); resolve(code); });
  });
  child.stderr.setEncoding("utf8").on("data", chunk => {
    nativeError = (nativeError + chunk).slice(0, 256);
  });
  function diagnostic(fallback) {
    // Only the collector's short operation/Win32 errors can leave the pipe.
    const message = nativeError.trim();
    return failure ?? (/^[A-Za-z][A-Za-z0-9 (),/:-]{1,150}$/.test(message) ? message : fallback);
  }
  try {
    await new Promise((resolve, reject) => {
      completed.then(() => reject(new Error(diagnostic("capture ended before readiness"))));
      child.stdout.on("data", chunk => {
        size += chunk.length;
        if (size > 16 * 1024 * 1024) {
          failure = "capture exceeded the pipe capacity";
          child.kill();
          return;
        }
        chunks.push(chunk);
        if (!ready && size >= 6) {
          const first = Buffer.concat(chunks).subarray(0, 7).toString("utf8");
          ready = /^ready\r?\n/.test(first);
          if (ready) resolve();
          else if (size >= 7) { failure = "unexpected capture readiness"; child.kill(); }
        }
      });
    });
  } catch (error) {
    child.kill();
    await completed;
    throw error;
  }
  return {
    async finish(hostPid, keys, completionCount) {
      child.stdin.end(`${hostPid}\n`);
      const code = await completed;
      assert(code === 0 && !failure, diagnostic("native scheduler capture failed"));
      const rows = Buffer.concat(chunks).toString("utf8").replace(/^ready\r?\n/, "");
      const evidence = decodeCoreHostCapture(rows, hostPid);
      const expectedRuns = keys.map(key => ({
        runKey: captureRunKey(key), expectedSpans: { admission: 1, result: 1 },
      }));
      const checkedPhases = new Set(["admission", "result"]);
      const checked = evidence.spans.filter(span => checkedPhases.has(span.owner));
      const runs = summarizeCoreResidentRuns({ ...evidence, spans: checked }, expectedRuns);
      const intermediate = evidence.spans.filter(span => !checkedPhases.has(span.owner));
      const topLevel = evidence.spans.filter(span => span.owner !== "worker-thread-launch");
      const coveredRuns = summarizeCoreResidentRuns({ ...evidence, spans: topLevel },
        expectedRuns.map(({runKey, expectedSpans}) => ({ runKey, expectedSpans: {
          ...expectedSpans, dispatch: null,
          "completion-prepare": completionCount, "completion-commit": completionCount,
        } })));
      return {
        frequency: evidence.frequency,
        runs,
        coveredRuns,
        // The workload gives independent counts for admission and result.
        // Report other observed spans without claiming complete coverage.
        intermediate: intermediate.length
          ? measureCoreResidentSpans({ ...evidence, spans: intermediate }) : [],
      };
    },
    async abort() {
      child.stdin.end();
      await completed;
    },
  };
}
