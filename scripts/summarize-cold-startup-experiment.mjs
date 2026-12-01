// Read the downloaded Windows comparison artifact without altering its evidence.
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {readFileSync,readdirSync} from 'node:fs';
import {join} from 'node:path';
import {analyzeColdStartup,latestWaitOccupancy} from './analyze-retained-lifecycle.mjs';

const [root,permitOption,...extra]=process.argv.slice(2);
assert(root && !extra.length && [undefined,'--compare-permit-limits'].includes(permitOption),
  'usage: node summarize-cold-startup-experiment.mjs ARTIFACT_DIRECTORY [--compare-permit-limits]');
const read=path=>JSON.parse(readFileSync(path,'utf8'));
const seen=[];
const missing=[];
let baseline;
for(const directory of readdirSync(root,{withFileTypes:true}).filter(entry=>entry.isDirectory())) {
  const path=join(root,directory.name);
  const manifest=read(join(path,'manifest.json'));
  const expectedHashes=manifest.evidenceFiles;
  for(const [name,hash] of Object.entries(expectedHashes)) {
    const bytes=readFileSync(join(path,name));
    assert.equal(createHash('sha256').update(bytes).digest('hex'),hash,`changed evidence: ${name}`);
  }
  const trial={trial:directory.name,order:manifest.initialCodeOrder??'dependency',
    readyLookup:manifest.readyCodeNoPrepareWait,recheckReadyCode:manifest.recheckReadyCode??false,
    profilePool:manifest.profilePool??null,
    permitLimit:manifest.initialStartupLimit,complete:manifest.complete,cases:[]};
  for(const row of manifest.cases) {
    const name=`${row.name}.json`;
    if(!Object.hasOwn(expectedHashes,name)) {
      missing.push({trial:trial.trial,case:row.name});
      continue;
    }
    const report=read(join(path,name));
    assert.equal(report.sourceCommit,manifest.sourceCommit);
    assert.equal(report.runtimeBuildSourceCommit,manifest.sourceCommit);
    const identity={source:manifest.sourceCommit,machine:report.machine,binaries:report.binaries,
      samplerSha256:manifest.harnessFilesSha256?.['scripts/measure-primitive-retention-job.py']??null};
    if (manifest.recheckReadyCode!==undefined) assert.equal(
      report.requestedControls?.DIY_EXPERIMENT_RETAINED_READY_CODE_RECHECK??null,
      manifest.recheckReadyCode?'1':null,'recheck control changed');
    if (!permitOption) identity.permitLimit=trial.permitLimit;
    else assert([2,4].includes(trial.permitLimit),'unexpected comparison permit limit');
    baseline??=identity;
    assert.deepEqual(identity,baseline,'mixed comparison source, machine, binaries or startup limits');
    const jobName=`${row.name}.job.json`;
    const job=Object.hasOwn(expectedHashes,jobName)?read(join(path,jobName)):null;
    if (!job) missing.push({trial:trial.trial,case:jobName});
    const evidence={layout:row.spec.layout,cadence:row.spec.cadence,
      checksPassed:row.checksPassed===true,missingMemoryReads:job?.missingProcessMemoryReads??null,
      retiredMemoryReads:job?.retiredProcessMemoryReads??null,
      unavailableMemoryReads:job?.unavailableProcessMemoryReads??null,
      jobCpuMs:job?.cpuMs??null,peakJobCommitBytes:job?.peakJobCommitBytes??null,
      jobExited:job?.allDescendantsExited??null,
      workspaceEmpty:report.workspaceAfterHostExit?.length===0,
      preparedProfileInvocations:row.preparedProfileEvidence?.invoked.length??null};
    if(row.spec.cadence!=='cold-paced') {
      trial.cases.push({...evidence,cancellationPassed:report.controlledCancellation?.passed??null,
        oldFaultResultFenced:report.workerFaultRecovery?.oldResultFence??null,
        guards:report.initialStartupComparison?.guards?.map(({action,passed})=>({action,passed}))??null});
      continue;
    }
    const burst=report.pacedRounds?.find(round=>round.round===0&&round.intervalMs===20);
    const key=burst?.attempts.at(-1)?.key;
    const observed=burst?.status && key
      ? analyzeColdStartup(burst.status,key,report.executedIds) : null;
    const workers=observed?.workers??[];
    const invokedProfiles=row.preparedProfileEvidence?.invoked;
    const latestUsingPreparedProfile=invokedProfiles===undefined || !key ? null : workers.filter(worker=>
      worker.state==='matched' && invokedProfiles.some(([epoch,node,attempt])=>
        epoch===key.sessionEpoch && node===worker.nodeId && attempt===worker.attempt)).length;
    const ready=workers.filter(worker=>worker.readinessNs!=null).sort((a,b)=>
      BigInt(a.readinessNs)>BigInt(b.readinessNs)?-1:BigInt(a.readinessNs)<BigInt(b.readinessNs)?1:0);
    trial.cases.push({...evidence,inputCounts:burst?.counts??null,
      latest:burst?.latestInput??null,expectedWorkers:report.executedIds.length,
      latestUsingPreparedProfile,
      matchedWorkers:workers.filter(worker=>worker.state==='matched').length,
      readyWorkers:ready.length,invalidEvents:observed?.invalidEvents??null,
      observedCompilerTransactions:workers.filter(worker=>worker.compilerTransaction?.state==='measured').length,
      observedReadyLookups:workers.filter(worker=>worker.readyCodeLookup?.state==='measured').length,
      observedReadyRechecks:workers.filter(worker=>worker.recheckedReadyCode).length,
      lastWaitOccupancy:latestWaitOccupancy(workers,ready[0],trial.permitLimit),
      lastReady:ready[0]??null});
  }
  for(const notRun of manifest.notRun??[])missing.push({trial:trial.trial,case:notRun});
  seen.push(trial);
}
assert(seen.length && baseline,'no cold trial evidence');
console.log(JSON.stringify({baseline,trials:seen,missing},null,2));
