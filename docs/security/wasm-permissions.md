# Verified Wasm permission subjects and sealed Sessions

Issue #276; follows [GUI import](wasm-package-gui.md). This is the Host authority library. The next execution/GUI integration must use it; the existing import dialog does not yet create execution grants.

## Immutable approval evidence

PermissionPlan::capture accepts a graph and per-instance VerifiedPackage proofs. It builds its own Registry from the nine canonical Host system adapters and those exact Wasm implementations; no caller-composed Registry or same-kind Native/deferred replacement is accepted. Every processing Node must have an isolated verified proof. Proofs sharing a kind must have identical captured implementation/authority; only their already-validated exact configs can be combined. Unknown/native processing implementations cannot label themselves trusted in a graph. Core validates exact prepared configs, ports/types, required inputs and cycles. PackageVerifier::verify_configs permits exact graph configs to be validated on the Host preparation thread before Core compilation. No guest is called from the Core actor's synchronous preparation path.

Execute subject SHA256 covers the actual captured Worker/DLL/module identity, package authorization subject, complete Node definition and a permission schema domain. Package labels and SemVer alone do not grant or change it. The existing package subject includes sorted capability declarations. The [dictionary broker](wasm-dictionary-broker.md) supports explicit dictionary.read bindings and resourceRead subjects; unsupported capabilities still fail closed.

For each Host source output port that can reach an external Node, an inputFlow subject includes that endpoint, destination instance, all nodes/definitions/effective configs and implementations on potentially reaching paths, and their edges. Branches are treated conservatively; actual NoOutput/conditions do not authorize a narrower flow. Fan-in/fan-out and transitive paths are covered without enumerating exponentially many individual paths. Adjacency lists and cached backward reach sets avoid repeated whole-edge scans. capture_with_cancel checks the preparation token between stages; Core compilation remains its existing synchronous operation.

Changing implementation, definition, requested capabilities, relevant config or route yields a new subject. Unrelated branches and graph array ordering do not. Every implementation is approved once per selected lifetime even with multiple instances; each source-port/destination route is separate. Keystrokes, runtime input revisions, Packet content and run IDs are absent from these subjects. Fixed graph config is fingerprinted, but its plaintext is not saved in the permission book.

### Bundled official Nodes keep approvals across updates (#367, Level 3)

A package whose exact framed digest and package ID are in the standard bundle pinned into this build of the application (`is_bundled_package`) is approved on a carry-over identity instead of its exact code. That identity covers the package ID, the complete Node definition (kind, version, ports, config schema), the sorted capability requests and the Host's own resource, network and inference policies, but no Worker/DLL/module or package authorization digest. So an application update that only changes the bundled code keeps the execute, inputFlow, resourceRead and inferenceUse approvals of that Node; any change to what the carry-over identity covers, or to a graph route, still yields a new subject.

- networkUse and secretUse subjects always use the exact-code identity, also for bundled Nodes: a Node that could send typed text or a saved secret off the PC is shown again whenever its code changes.
- A package the user installed is never bundled, even with an official-looking package ID, because its framed digest is not pinned into the build. It stays bound to its exact code.
- The bundled code arrives through the same installer as the application itself, so trusting the update of the application already trusts this code. The maintainer approved this trade-off on 2026-12-14.

ApprovalSubject and PermissionPlan have private constructors and no Deserialize/string-to-authority API. Serialized review IDs are display/selection identifiers, not executable permits.

## Host lifecycle

The trusted launcher selects/owns the permission data directory, outside guest-visible caches, with no guest write access. PermissionBook::open requires that directory to exist, canonicalizes it and rejects reparse/storage children. Several live Hosts share one book (#344); see [Shared book and generations](#shared-book-and-generations-344).

open_session consumes the exact compiled snapshot from PermissionPlan and creates a private ready Core controller. PendingPermissionSession exposes review requests and missing IDs, never that raw controller. approve accepts only IDs present in that immutable Host-held review, either ThisSession or Saved; unknown/duplicate/empty selections are refused. UI handlers must derive the pending Session from their own current Host state, never a browser-supplied raw controller/epoch.

activate requires every execute and input-flow subject, uses the controller's actual epoch/version, grants the exact targets and immediately seals the sole controller. PermissionSession exposes only GuardedController, which cannot prepare or switch to a different graph. There is no API to take an unrelated ExecutionPlan and combine it with an approved proof. Dropping the owner, revocation or protection closes retained controller clones/results. A graph change needs a new immutable Session; unchanged saved subjects can be reused without another prompt.

ThisSession is memory-only and removed on pending/active Session close. Saved stores only a strict formatVersion=1 and sorted SHA256 IDs in permissions.json. It excludes Session/run keys, input/config/Packet text and secret values. An exclusive owner plus synced temporary file/same-directory atomic replacement prevents a partial saved grant. Selection limits are Host policy; the book file size is an explicit argument.

A failed save creates no new persistent or in-memory saved authority. revoke_id removes the saved and all Session-only grants in memory immediately and invalidates affected live bindings before writing the book. If the book cannot be rewritten, the revocation is recorded separately (see [Withdrawals the book cannot store](#withdrawals-the-book-cannot-store-526)). Only when that record fails too is revocation an error, `permission-withdrawal-unsaved`, which must be shown: live authority is gone and does not return in that Host, but the previous on-disk grant may still exist across restart. Do not claim successful durable revocation in that case. Book directories and ancestor ACLs are trusted Host deployment state; this is not protection from another process already holding the user's full filesystem authority.

Manual OR automatic protection invalidates pending generations and live bindings on every transition. Turning it off cannot resurrect an old pending/active Session or retained result. Saved choices remain for a newly created Session. Explicit reapproval after revocation also uses a fresh Host-held Session.

Withdrawal invalidates visibility and requests real cancellation immediately. Core/adapter continues to own physical execution until the original Worker and IO actually end. PermissionSession drop is not an assertion that the OS process has already exited; callers use the existing Host usage/termination observation before reporting physical release.

## Shared book and generations (#344)

The Editor and each application using the IME run their own Host with their own graphs, Sessions, one-time consent and manual protection. They share only the saved permission book and the secret vault. The maintainer approved replacing "one live Host owns the book" with "one writer at a time and one valid permission generation" in #344.

- `permissions.generation` holds the current generation (absent means 0). Each Host keeps `permissions-<generation>.lease` open for the generation it runs under, and reads the generation again after taking the lease.
- Saving a grant rereads and merges the book under the short `permissions.write` guard. Other Hosts may keep denying it until they restart; that is the safe direction.
- Revocation withdraws local authority first, saves the removal, then advances the generation. Other Hosts watch the directory and also check the generation before every operation and before publishing its response. A Host whose active plan required a removed subject withdraws it, waits for its physical work to end and only then releases the older lease. Other Hosts adopt the new generation without stopping.
- `revoke` replies `{revoked:true, complete}`. `complete` is true only when no process holds an older lease, confirmed by opening each one exclusively. After 2 seconds it is false: the removal is saved, but a Host that has not responded may still be using the old grant. No process is killed. Revoking the same ID again confirms again.
- Replacing or deleting a secret advances the generation too. A Host that sees a changed vault ends its Sessions before releasing the older lease.
- `permissions.revoking` marks a removal whose announcement was interrupted; the next Host to open the book announces it. An unreadable generation or book permits nothing until it is readable.
- A Host from before #344 opens `permissions.lock` exclusively, so old and new Hosts refuse each other with `permission-in-use` (exit code 75).

If a Host is killed, Windows closes its lease and its kill-on-close Job ends its Worker. The Worker may take a moment longer to exit, as before #344, but nothing receives its output. A grant revoked and saved again before another Host notices is treated by that Host as unchanged. Text already handed to the application by the IME is outside this guarantee.

## Withdrawals the book cannot store (#526)

When `permissions.json` cannot be read or replaced, revocation creates an empty file `permissions-refused-<subject ID>` next to it. It holds no content and replaces nothing, so it can succeed when the book cannot be rewritten.

- Every read of the book subtracts the refusals. They are read before the book, and a writer removes one only after the book no longer contains its grant, so a reader never sees the grant without its refusal.
- The reply is `{revoked:true, complete, deferred:true}`. If the generation could not be advanced either, `complete` is false.
- The next Host to open the book, or the next saved grant, moves the refusals into the book and removes them. If that fails they keep applying.
- New saved consent for a refused subject takes effect only once its refusal has been removed. Otherwise approval is an error and the grant stays withdrawn.
- A directory that accepts no new file at all cannot hold this record either; that is the `permission-withdrawal-unsaved` error. A version from before #526 does not read the refusals, so going back to one before the book was updated may restore the grant.

## Evidence and remaining work

Real-file unit tests cover refusal of an exclusive owner, shared Hosts and generation release, Session-only absence from disk, saved reopen, malformed/unknown/duplicate/oversized book refusal, actual sharing-lock save failure, a deferred revocation that survives reopening, renewed consent after it, the error when nothing can be recorded, and protection/close generations.

wasm_permission_probe uses actual AppContainer Wasm and Core Sessions. It checks default deny and forged selections, execute/input-flow approval, same-code instance deduplication, order/unrelated branch stability, source/config/code changes, metadata stability, unsupported added capabilities, ThisSession expiry, saved reopen/reuse, protected pending and retained Sessions, real infinite guest withdrawal after OS process start, true exit/slot release and recovery. scripts/check-wasm-v3.ps1 runs it alongside all prior regressions.

GUI consent controls and external Registry execution, typed dictionary/network/API-secret brokers, official packages/bundle cutover, and full IME integration are not completed by this library PR. Existing legacy Registry/Editor behavior and formal contracts remain unchanged.
## Canonical system-only plans (#282)

A graph containing only input.text, demo.packet, e2e.input and e2e.output has no external execution or input-flow subjects. PermissionPlan still compiles it using its own canonical Registry and no caller-supplied implementation. The permission layer can internally seal that exact private controller without an external grant target. The public arbitrary-controller ExecutionGate.seal entry continues refusing an empty grant set; this is not a Native-processing fallback or a general permission bypass.

Each permission Binding directly owns a sealed-controller clone and closes it on invalidation, in addition to revoking its external job targets. Thus a graph with zero external targets still loses retained controllers/results on manual/automatic protection or Session-owner closure. Unprotect never resurrects the old Session. Failed sealing revokes any already-created job grants before returning. No synthetic permission subject is minted or persisted for trusted system Nodes.

The unit test compiles/runs a real input.text graph, refuses an unverified processing kind and public empty-target sealing, and checks protection/unprotect and retained clones after owner drop. The production Host integration also prepares with zero approval requests, executes the system output, observes zero guest Worker processes and rejects old payloads after protection/unprotect. Formal Node fixtures and runtime SDK remain unchanged.
