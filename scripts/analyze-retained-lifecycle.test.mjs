import test from 'node:test';
import assert from 'node:assert/strict';
import {analyzeColdStartup,analyzeRetainedLifecycle,latestWaitOccupancy} from './analyze-retained-lifecycle.mjs';
const event=(phase,atNs,attempt='1')=>({phase,atNs,attempt,processId:17,runId:null});
test('count only same-clock known occupancy during the last Worker wait',()=>{
  const worker=(start,end,drops=0)=>({phaseDrops:drops,readinessNs:end,
    startupGate:{state:'measured',startNs:'1000000',endNs:start}});
  const last=worker('10000000','17000000');
  const others=[worker('500000','8000000'),worker('4000000','16000000'),
    worker('8000000','12000000'),worker('2000000','16000000',1)];
  others[1].launchToReadiness={state:'measured',startNs:'5000000',endNs:'16000000'};
  assert.deepEqual(latestWaitOccupancy([last,...others],last,2),
    {intersectingWorkers:3,peakObservedOccupancy:2,observedFullMs:6,observedSlotMs:15,
      phaseSlotMs:{startupToCodeReady:null,codeReadyToNativeLaunch:null,launchToReadiness:5},
      unclassifiedSlotMs:10});
});
function status(phases,epoch='epoch') {
  return {sessionEpoch:epoch,state:{activePlanVersion:'1'},retainedWorker:{callSamples:[{
    nodeIds:['node'],calls:{phaseDropped:0,phases},
  }]}};
}
test('attribute cold startup only to the Worker that served the latest input',()=>{
  const key={sessionEpoch:'epoch',planVersion:'1',runId:'7'};
  const finished={...event('invocation-call-finished','12000000','2'),runId:'7'};
  const phases=[
    event('code-compiler-transaction-started','1000000'),
    event('code-compiler-transaction-finished','5000000'),
    event('preparation-permit-skipped-ready-code','6000000','2'),
    event('code-preparation-cache-hit','7000000','2'),
    event('readiness-observed','9000000','2'),
    finished,
  ];
  const [worker,missing]=analyzeColdStartup(status(phases),key,['node','missing']).workers;
  assert.equal(worker.processId,17);
  assert.equal(worker.attempt,'2');
  assert.equal(worker.readyCodeLookup.ms,1);
  assert.equal(worker.compilerTransaction.state,'not-observed');
  assert.equal(worker.readinessNs,'9000000');
  assert.equal(missing.state,'unmatched-call');
  assert.equal(analyzeColdStartup(status(phases,'previous'),key,['node']).workers[0].state,'unmatched-call');
  phases[4]={...phases[4],processId:18};
  assert.equal(analyzeColdStartup(status(phases),key,['node']).workers[0].state,'unmatched-worker');
});
test('deduplicate snapshots and use same-cohort differences without hiding missing spans',()=>{
  const phases=[event('profile-create-started','1000000'),event('profile-create-finished','4000000')];
  const result=analyzeRetainedLifecycle([status(phases),status(phases)]);
  assert.equal(result.owners[0].observedEvents,2);
  assert.equal(result.owners[0].attempts[0].spans.profileCreate.ms,3);
  assert.equal(result.owners[0].attempts[0].spans.aclRelease.state,'not-observed');
  assert.equal(result.owners[0].attempts[0].spans.aclRelease.ms,undefined);
});
test('separate contexts and report already-ended or invalid order without negative/clamped latency',()=>{
  const phases=[event('original-process-io-ended','1000'),event('retirement-requested','2000')];
  const result=analyzeRetainedLifecycle([status(phases),status(phases,'next')]);
  assert.equal(result.owners.length,2);
  const span=result.owners[0].attempts[0].spans.retirementToOriginalExit;
  assert.equal(span.state,'exit-before-retirement-request');assert.equal(span.ms,undefined);
});
test('measure launch stages with observed endpoints and preserve a missing resume result',()=>{
  const phases=[event('native-launch-started','1000000'),
    event('native-create-process-started','2000000'),event('native-create-process-finished','7000000'),
    event('native-job-token-check-started','8000000'),event('native-job-token-confirmed','10000000'),
    event('native-resume-thread-started','15000000'),event('readiness-observed','35000000')];
  const spans=analyzeRetainedLifecycle([status(phases)]).owners[0].attempts[0].spans;
  for(const [name,ms] of Object.entries({launchSetup:1,createSuspendedProcess:5,createdToVerification:1,confirmJobAndToken:2,
    verifiedToResume:5,launchToReadiness:34})) assert.equal(spans[name].ms,ms);
  for(const name of ['resumeThread','resumedToReadiness']) assert.equal(spans[name].state,'not-observed');
  const complete=analyzeRetainedLifecycle([status([...phases,event('native-resume-thread-finished','16000000')])]);
  assert.equal(complete.owners[0].attempts[0].spans.resumedToReadiness.ms,19);
});
test('split ACL cleanup only when each boundary was recorded for the same attempt',()=>{
  const phases=[event('acl-release-started','1000000'),event('runtime-acl-release-started','4000000'),
    event('runtime-acl-release-finished','8000000'),event('acl-release-finished','10000000')];
  const spans=analyzeRetainedLifecycle([status(phases)]).owners[0].attempts[0].spans;
  for(const [name,ms] of Object.entries({aclRelease:9,moduleAclRelease:3,runtimeAclRelease:4,
    runtimeLeaseDrop:2})) assert.equal(spans[name].ms,ms);
  const old=analyzeRetainedLifecycle([status([phases[0],phases[3]])]).owners[0].attempts[0].spans;
  assert.equal(old.aclRelease.ms,9);
  for(const name of ['moduleAclRelease','runtimeAclRelease','runtimeLeaseDrop'])
    assert.equal(old[name].state,'not-observed');
});
test('separate a compile transaction from verification and a later cache hit',()=>{
  const phases=[event('code-preparation-started','1000000'),
    event('code-compiler-transaction-started','2000000'),event('code-compiler-transaction-finished','9000000'),
    event('code-compiler-output-verified','11000000'),event('code-preparation-finished','12000000'),
    event('code-preparation-started','20000000','2'),event('code-preparation-cache-hit','20010000','2'),
    event('code-preparation-finished','20020000','2')];
  const [compiled,reused]=analyzeRetainedLifecycle([status(phases)]).owners[0].attempts;
  assert.equal(compiled.spans.compilerTransaction.ms,7);
  assert.equal(compiled.spans.compilerOutputVerification.ms,2);
  assert.equal(compiled.spans.verifiedCodeToPreparationEnd.ms,1);
  assert.equal(compiled.codeCacheHitEvents,0);
  assert.equal(reused.codeCacheHitEvents,1);
  assert.equal(reused.spans.compilerTransaction.state,'not-observed');
  assert.equal(reused.spans.compilerTransaction.ms,undefined);
});
