// All differences below use the same Host cohort clock. These are observations,
// not OS exit receipts or permission/quota decisions. No missing interval is 0.
const pairs={
  startupGate:['attempt-started','startup-permit-acquired'],
  preparationGate:['preparation-permit-waiting','preparation-permit-acquired'],
  codePreparation:['code-preparation-started','code-preparation-finished'],
  startupToCodeReady:['startup-permit-acquired','code-preparation-finished'],
  codeReadyToNativeLaunch:['code-preparation-finished','native-launch-started'],
  compilerTransaction:['code-compiler-transaction-started','code-compiler-transaction-finished'],
  compilerOutputVerification:['code-compiler-transaction-finished','code-compiler-output-verified'],
  verifiedCodeToPreparationEnd:['code-compiler-output-verified','code-preparation-finished'],
  profileCreate:['profile-create-started','profile-create-finished'],
  codeAccess:['code-access-started','code-access-finished'],
  jobCreate:['job-create-started','job-create-finished'],
  launchToReadiness:['native-launch-started','readiness-observed'],
  launchSetup:['native-launch-started','native-create-process-started'],
  createSuspendedProcess:['native-create-process-started','native-create-process-finished'],
  createdToVerification:['native-create-process-finished','native-job-token-check-started'],
  confirmJobAndToken:['native-job-token-check-started','native-job-token-confirmed'],
  verifiedToResume:['native-job-token-confirmed','native-resume-thread-started'],
  resumeThread:['native-resume-thread-started','native-resume-thread-finished'],
  resumedToReadiness:['native-resume-thread-finished','readiness-observed'],
  retirementToOriginalExit:['retirement-requested','original-process-io-ended'],
  aclRelease:['acl-release-started','acl-release-finished'],
  moduleAclRelease:['acl-release-started','runtime-acl-release-started'],
  runtimeAclRelease:['runtime-acl-release-started','runtime-acl-release-finished'],
  runtimeLeaseDrop:['runtime-acl-release-finished','acl-release-finished'],
  profileDelete:['profile-delete-started','profile-delete-finished'],
  retirementToOwnerJoin:['retirement-requested','owner-joined'],
};
function interval(events,begin,end) {
  const starts=events.filter(event=>event.phase===begin),ends=events.filter(event=>event.phase===end);
  if(starts.length!==1 || ends.length!==1 || starts[0].atNs==null || ends[0].atNs==null)
    return {state:'not-observed',beginEvents:starts.length,endEvents:ends.length};
  const start=BigInt(starts[0].atNs),finish=BigInt(ends[0].atNs);
  if(finish<start)return {state:begin==='retirement-requested' && end==='original-process-io-ended'
    ?'exit-before-retirement-request':'reverse-observation-order',startNs:String(start),endNs:String(finish)};
  return {state:'measured',ms:Number(finish-start)/1e6,startNs:String(start),endNs:String(finish)};
}
export function analyzeRetainedLifecycle(statuses) {
  const owners=new Map();let invalidEvents=0;
  for(const status of statuses.filter(Boolean)) {
    for(const bundle of status.retainedWorker?.callSamples ?? []) {
      const context=[status.sessionEpoch,status.state?.activePlanVersion,bundle.nodeIds];
      const key=JSON.stringify(context);
      if(!owners.has(key))owners.set(key,{context,events:new Map(),maxReportedDrops:0});
      const owner=owners.get(key);
      owner.maxReportedDrops=Math.max(owner.maxReportedDrops,bundle.calls.phaseDropped ?? 0);
      for(const event of bundle.calls.phases ?? []) {
        if(event.atNs!==null && (typeof event.atNs!=='string' || !/^\d{1,20}$/.test(event.atNs))) {invalidEvents++;continue;}
        owner.events.set(JSON.stringify(event),event);
      }
    }
  }
  const result={scope:'Host observations within each evaluation cohort; not OS receipts',invalidEvents,owners:[]};
  for(const owner of owners.values()) {
    const events=[...owner.events.values()].sort((a,b)=>a.atNs===null?1:b.atNs===null?-1:
      BigInt(a.atNs)<BigInt(b.atNs)?-1:BigInt(a.atNs)>BigInt(b.atNs)?1:0);
    const attempts=[...new Set(events.map(event=>event.attempt).filter(id=>id!==null))];
    const item={context:owner.context,observedEvents:events.length,maxReportedDrops:owner.maxReportedDrops,
      unknownAttemptEvents:events.filter(event=>event.attempt===null).length,attempts:[],invocations:[]};
    for(const attempt of attempts) {
      const own=events.filter(event=>event.attempt===attempt);
      item.attempts.push({attempt,processIds:[...new Set(own.map(e=>e.processId).filter(pid=>pid!==null))],
        codeCacheHitEvents:own.filter(event=>event.phase==='code-preparation-cache-hit').length,
        spans:Object.fromEntries(Object.entries(pairs).map(([name,[a,b]])=>[name,interval(own,a,b)]))});
    }
    const runs=[...new Set(events.map(event=>event.runId).filter(id=>id!==null))];
    for(const runId of runs) {
      const own=events.filter(event=>event.runId===runId);
      item.invocations.push({runId,offeredToDequeued:interval(own,'invocation-offered','invocation-dequeued'),
        offeredToCall:interval(own,'invocation-offered','invocation-call-started'),
        observedCall:interval(own,'invocation-call-started','invocation-call-finished')});
    }
    result.owners.push(item);
  }
  return result;
}

// Use the snapshot captured at the end of the first burst. Later inputs may
// overwrite its startup phase events in the bounded diagnostic ring.
export function analyzeColdStartup(status, key, executedIds) {
  const lifecycle = analyzeRetainedLifecycle([status]);
  const byNode = new Map(lifecycle.owners.map(owner => [owner.context[2][0], owner]));
  const bundles = new Map(status.retainedWorker.callSamples.map(bundle => [bundle.nodeIds[0], bundle]));
  const workers = executedIds.map(nodeId => {
    const bundle = bundles.get(nodeId);
    const calls = (bundle?.calls.phases ?? []).filter(event => event.phase === 'invocation-call-finished'
      && event.runId === key.runId && event.processId > 0);
    const owner = byNode.get(nodeId);
    if (calls.length !== 1 || owner?.context[0] !== key.sessionEpoch || owner.context[1] !== key.planVersion)
      return {nodeId, state:'unmatched-call'};
    const [call] = calls;
    const attempt = owner.attempts.find(row => row.attempt === call.attempt);
    if (attempt?.processIds.length !== 1 || attempt.processIds[0] !== call.processId)
      return {nodeId, state:'unmatched-worker'};
    const phases = bundle.calls.phases.filter(event => event.attempt === call.attempt);
    const readiness = phases.filter(event => event.phase === 'readiness-observed'
      && event.processId === call.processId);
    const skipped = interval(phases, 'preparation-permit-skipped-ready-code', 'code-preparation-cache-hit');
    return {nodeId, state:'matched', attempt:call.attempt, processId:call.processId,
      phaseDrops:owner.maxReportedDrops, readinessNs:readiness.length === 1 ? readiness[0].atNs : null,
      startupGate:attempt.spans.startupGate, preparationGate:attempt.spans.preparationGate,
      codePreparation:attempt.spans.codePreparation, compilerTransaction:attempt.spans.compilerTransaction,
      startupToCodeReady:attempt.spans.startupToCodeReady,
      codeReadyToNativeLaunch:attempt.spans.codeReadyToNativeLaunch,
      profileCreate:attempt.spans.profileCreate,
      codeAccess:attempt.spans.codeAccess,
      recheckedReadyCode:phases.some(event=>event.phase==='preparation-permit-rechecked-ready-code'),
      launchToReadiness:attempt.spans.launchToReadiness, readyCodeLookup:skipped};
  });
  return {key, invalidEvents:lifecycle.invalidEvents, workers};
}

// Only count provable occupancy up to the readiness reading, on one Host clock.
// Other attempts may have held slots outside these intervals.
export function latestWaitOccupancy(workers,lastReady,limit) {
  const wait=lastReady?.startupGate;
  if(wait?.state!=='measured' || !Number.isInteger(limit) || limit<1)return null;
  const from=BigInt(wait.startNs),to=BigInt(wait.endNs);
  const boundaries=new Map();
  let intersectingWorkers=0;
  const phases={startupToCodeReady:0n,codeReadyToNativeLaunch:0n,launchToReadiness:0n};
  const coveredPhases=new Set();
  let observedSlotNs=0n;
  for(const worker of workers) {
    if(worker===lastReady || worker.phaseDrops!==0 || worker.startupGate?.state!=='measured'
        || worker.readinessNs==null)continue;
    const acquired=BigInt(worker.startupGate.endNs),ready=BigInt(worker.readinessNs);
    const start=acquired>from?acquired:from,end=ready<to?ready:to;
    if(end<=start)continue;
    intersectingWorkers++;
    observedSlotNs+=end-start;
    for(const phase of Object.keys(phases)) {
      const span=worker[phase];
      if(span?.state!=='measured')continue;
      const left=BigInt(span.startNs),right=BigInt(span.endNs);
      if(left<acquired || right>ready)continue;
      const overlap=(right<end?right:end)-(left>start?left:start);
      if(overlap>0n){
        phases[phase]+=overlap;
        coveredPhases.add(phase);
      }
    }
    boundaries.set(start,(boundaries.get(start)??0)+1);
    boundaries.set(end,(boundaries.get(end)??0)-1);
  }
  let current=0,peak=0,last=from,knownFull=0n;
  for(const [tick,change] of [...boundaries].sort(([a],[b])=>a<b?-1:a>b?1:0)) {
    if(current>=limit)knownFull+=tick-last;
    current+=change;
    peak=Math.max(peak,current);
    last=tick;
  }
  const ms=ns=>Number(ns)/1e6;
  const accounted=Object.values(phases).reduce((sum,ns)=>sum+ns,0n);
  return {intersectingWorkers,peakObservedOccupancy:peak,observedFullMs:ms(knownFull),
    observedSlotMs:ms(observedSlotNs),
    phaseSlotMs:Object.fromEntries(Object.entries(phases).map(([phase,ns])=>[phase,coveredPhases.has(phase)?ms(ns):null])),
    unclassifiedSlotMs:accounted<=observedSlotNs?ms(observedSlotNs-accounted):null};
}
