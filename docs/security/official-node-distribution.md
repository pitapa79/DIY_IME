# Pinned official Wasm distribution and catalog setup

Issue #296; part of #257. The producer lives in [DIY_IME2_node](https://github.com/pitapa79/DIY_IME2_node/pull/16). Main contains compiled distribution data, not a new processing Rust dependency. The selected source is commit `ed6c97cd8bc22a2a26b4bc71c141fbc4f20e936e`, an ancestor of merged Node PR16. That exact source build was tested before subsequent documentation/test-helper changes.

`distribution/official` stores one default-feature release Wasm, the 48 original raw manifest byte sequences, original index and build receipt. This avoids storing 48 identical module copies. The loader reconstructs the exact original DIY2NODE frames and checks every original frame digest/size, aggregate size, kind/version/identity, inventory classification/status and module identity. Source repository/commit, index, receipt and module hashes are compiled into Main from pin.json. Replacing the on-disk pin file or supplying an imported index cannot create official status. The index is not a signature or a runtime grant.

The selected module uses Rust1.90.0 and public source/registry path remapping; its actual normal/AppContainer ABI, all48 complete definitions and original packages were checked. The build receipt records the exact artifact hashes. This is an explicit artifact/source pin, not a claim of bit-identical compiler output on every machine. Runtime/configuration proof remains mandatory.

## Fixed Host operation

The launcher may add an absolute `officialRoot` to the existing trusted ManagerConfig. Browser requests and package manifests cannot choose that root. Without it, setup returns `official-unavailable`. Existing configuration remains valid. A framed request with operation `{ "method": "bootstrap" }` has no upload payload, paths, policy overrides or approval flags. Unsolicited payload is refused and the connection closes under the existing framing rules.

One setup call installs at most16 missing packages, within the configured byte bound. Every selected package passes the existing actual isolated describe/default-config verification, Catalog review and atomic commit. It accepts only New changes; a concurrent import cannot turn setup into upgrade/rebuild consent. Subsequent calls resume from stored objects. The report includes sourceCommit, installed/present/pending IDs, conflicts, complete and executionPermissionGranted=false. A complete=false report with no pending IDs means existing entries need explicit user review; callers must not retry forever.

An exact present package is re-read and framing/digest/manifest verified. Corrupt or missing stored objects fail rather than being silently repaired. A different existing same-ID package, including an older version, or a different package with the expected kind is preserved and reported. Unrelated user packages are retained. There is no automatic downgrade, upgrade, rebuild or replacement. A later explicit import uses the normal GUI review and confirmation.

Cancellation uses the existing manager request token and isolated Worker ending. Cancellation before commit produces no new visible batch. A committed earlier batch remains and is reused after restart; an atomic commit already in progress can finish. Catalog revision guards reject concurrent changes. Setup never grants Node execution, input flow, dictionary reads, network or secrets. It does not invoke Prepare or processing with user input. Supported dictionary declarations can be installed before binding resources; runtime still requires the fixed provider and explicit approval. Isolation failure refuses installation with no native fallback.

## Per-Node bundle (#291)

The 57 standard packages use the independent release format from [DIY_IME_node #136](https://github.com/pitapa79/DIY_IME_node/issues/136): one package and one module per Node, release `1fe12c7d19916807b867d2463b0bca773d534062` (CI run 50984472772). `scripts/import-official-node-releases.mjs ARTIFACT RUN_ID` verifies the downloaded `node-releases-<commit>` artifact (index, receipt, every frame, module and manifest) and writes:

- `packages/<kind>.diynode`: the exact frames of the 57 bundled kinds, byte for byte as released.
- `node-release-index.json` and `node-releases.build-receipt.json`: the release index of all approved kinds (57 bundled and 3 optional) and its receipt, unchanged.
- `bundled.json`: the standard bundled list (package ID, kind, version and frame SHA-256). Choosing the bundled Nodes changes only this list; it never rebuilds a module. Unknown, duplicate, optional or differing entries are refused.
- `pin.json` (format 2): source, run, and the SHA-256 of the index, receipt and bundled list. The index and list are compiled into Main and checked against the pin; the loader then checks each frame against them.

`legacy/` keeps the frozen shared-Wasm bundle described above (pin, index, receipt, 48 manifests and the module). It is never installed by setup. Main uses it only to recognize, by exact framed digest, packages that existing data roots already hold, so that they keep working, keep the fixed official pipeline and keep ahead-of-time compilation until the person updates.

#408 adds `official.experimental.dictionary-exact-merge` to the 54 independent packages. Setup installs only the missing package on an up-to-date catalog. The merger receives candidates from the graph and requests no capabilities. Each lookup still needs dictionary read consent. An earlier manual import with the same kind remains a conflict and cannot transfer its execution grant to this package.

#416 adds `official.experimental.learning-rerank` (DIY_IME_node #175) in the same way: one more independent package with its own Wasm, no capabilities, installed by setup as the only missing package on an up-to-date catalog. The 55 other packages are byte for byte those of the previous release. It reorders candidates from the graph; the learning lookup that feeds it still needs learning read consent.

#419 updates it to 0.2.1 (DIY_IME_node #177): two optional inputs, `weights` and `suppressed`, for the personal-dictionary adjustments. The package ID, capabilities and the other 55 packages are unchanged; the importer checks the manifest against `tests/contracts/learning_rerank_definition.json`.

#424 adds `official.text.dictionary-lattice` (DIY_IME_node #179, #181), which converts a whole reading with several dictionary files. It requests `dictionary.read` with the binding `lattice`; every file still needs its own read consent. The package describes the Node and checks settings only. The modules that build and search the index, `lattice-dictionary-producer.wasm` and `lattice-dictionary-consumer.wasm`, come from the same release artifact; the importer checks them against the receipt and Main against hashes compiled into `fixed_pipeline.rs`. No dictionary is bundled. The 56 other packages are unchanged.

#425 updates it to 0.2.1 (DIY_IME_node #182): three optional inputs, `learned`, `weights` and `suppressed`, that the system Node `search.bias` fills so that learning counts, manual weights and suppression apply inside the search. The package ID, capabilities and the other 56 packages are unchanged; both companion modules are rebuilt and their hashes in `fixed_pipeline.rs` updated.

Migration, as approved in #291:

- A new data root installs the per-Node packages. Setup still accepts only New changes.
- An existing data root keeps the frozen packages; setup reports them as `conflicts` and lists them in `upgradable`. Nothing is replaced on application update.
- `{ "method": "updateReview" }` reviews up to 16 bundled packages whose installed package is exactly the frozen one. It refuses anything but an upgrade of those packages; packages a person imported are never offered. Only the person's `commit` of that review replaces them. The Editor's Node packages dialog runs the review, shows the list and, after the person confirms, commits each batch. Execution permissions are not copied: the module changes, so the Editor then opens the IME graph (the saved IME profile, or the default official dictionary graph) for the normal permission review.
- The same explicit update also offers an earlier official frame of an independently released bundled package (#419): `identity::SUPERSEDED` lists (package ID, kind, framed digest) of frames that an earlier build installed, starting with `experimental.learning-rerank` 0.2.0 (replaced by 0.2.1 in #492) and `text.dictionary-lattice` 0.2.0 (replaced by 0.2.1 in #425). Bootstrap still never replaces an entry; a person's own import of another build is never offered. Whenever an import changes a bundled package, add its previous frame to that list.
- Declining keeps the frozen packages working. To go back after updating, reinstall the previous application version and confirm the downgrade in the normal import review; permission files are not restored.
- The fixed official pipeline accepts four stages from one pinned generation: all bundled, or all frozen. A mixed set uses the normal path.
- Installed code (`official-compiled.bin`, format `DIYIC002`) holds one entry per pinned official module: the 48 bundled modules and the frozen one. The Host reads only the entry of its module.

The 8 optional packages keep their own distribution in this change.

## Verification and remaining distribution work

Unit tests reconstruct all48 exact original frames and check cancellation/selected bounds, same-ID/same-kind preservation and imported-index rejection. `scripts/check-official-bootstrap.mjs MANAGER HOST WORKER DLL OFFICIAL_DIRECTORY RESOURCE_CONTRACT` tests first install, process restart after16, idempotent no-op/catalog revision, stored-object corruption, preservation of an older existing same-ID package, cancellation and the real registered romaji/dictionary/select/stringify graph. The graph checks exact52 definitions, all9 input/execution/resource subjects, Unicode/ties/unknown/empty Data and saved permission reopening. Assets are local, with no cross-repository checkout or token. CI runs this with the other real Wasm checks.

The old in-Main processing copies remain until the compiled application distribution and default external cutover are verified. This change is the safe catalog bootstrap backend. The complete offline Windows launcher/static GUI, user-facing bootstrap progress/conflict handling, default external execution, release performance and combined/visual QA are subsequent work. It does not implement TSF, hotkeys, Native isolation-off or public signing.