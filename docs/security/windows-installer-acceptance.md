# Windows developer installer acceptance

This checklist supplies the acceptance evidence for the development-only Windows x64 installer in [#306](https://github.com/pitapa79/DIY_IME/issues/306). The existing [ZIP validation](windows-application-distribution.md) remains a separate CI check.

## Build and identify the installer

Build the existing Windows distribution with `-IncludeDeveloperTsf` and a full `-SourceCommit`, using the same pinned inputs as Windows CI. `scripts/build-windows-installer.ps1` takes that build directory, the same 40-character commit, an MSI version with three numeric fields, and a new `.msi` output path. Run the builder with PowerShell 7, Node and WiX 7.0.1. Pass `-AcceptWixEula` after reviewing the [WiX terms](https://docs.firegiant.com/wix/osmf/). The builder checks the complete distribution before generating WiX file components, then produces the MSI and a JSON receipt containing source, version, and SHA-256. The original bundle manifest and compiled notices are inside the MSI. Repeating the procedure uses the same pinned source and tool inputs. The procedure does not assert identical MSI or signature bytes across machines.

In Windows CI, the installer is an artifact named `windows-developer-installer-<commit>`. CI verifies the administrative image against the original manifest. On the hosted runner, an older test MSI with the same payload is installed. A separate, unpublished test package fails within the upgrade transaction so CI can check that the old package is restored. The runner then upgrades to the MSI being published while a process keeps the older TIP DLL loaded, repairs it and checks that only the new version folder remains, checks that repair is refused with guidance while a process has the developer TIP DLL loaded, and uninstalls it. The checks cover the shortcut, COM and TSF registration, installed file hashes, and preservation of a synthetic user file. Interactive UAC, actual TSF keys, updates with changed permissions, live interruption or cancellation, and Runtime absence remain part of dedicated Windows acceptance.

The developer MSI installs each version into its own folder, `Program Files\DIY IME Developerersions\<version>`, and points the TSF registration and Start shortcut at the newest one. Start the Editor from `DIY IME Developer Editor` in Start. Choose `DIY IME (Developer)` in Windows input settings if you want to use the TSF profile. The Editor uses the normal account and gives the existing official WebView2 installation guidance if the Runtime is unavailable. Install, repair, upgrade and removal affect machine-owned program files. Installing a newer version does not need the IME closed: applications started afterwards use the new version, applications that already loaded the IME keep the older copy until they restart, and the older folder is removed by the next maintenance or deleted at the next Windows restart. If an older Host or its settings are already gone, the older copy passes keys through instead of converting. This side-by-side layout applies to the developer installer only; the update method for an official distribution is decided separately. Repair and removal of the installed version still need its files closed: close the Editor and applications using the developer IME, and because Windows keeps a used IME loaded in programs such as Explorer, switch to another input method and sign out and in first. Otherwise setup stops, keeps the installed state and shows that guidance. The standard ZIP remains available independently.

## Dedicated test Windows installation

Start from a Windows x64 machine or VM that can be reset and has no developer tools installed. An installed Evergreen Runtime is suitable for this trial. Use a regular test account with no personal IME data and keep a baseline snapshot or equivalent recovery point.

Copy only the acceptance script and the exact installer artifacts to the guest. From its ordinary account, run the read-only check using the built-in PowerShell:

```powershell
powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File .\check-windows-installer-baseline.ps1 -RequireClean
```

Keep its JSON output with the Windows image provenance and installer SHA-256. The script checks commands, common install locations, installed-product entries, the current account's elevation, WebView2 environment overrides and [Microsoft's documented Runtime registration entries](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution#detect-if-a-webview2-runtime-is-already-installed). Supply the provenance of the clean Windows image as evidence that the guest has no developer tools. The script’s local observations cannot establish that a portable tool is absent from every directory.

From the same ordinary test account, capture the product state before changing anything, after declining UAC, after successful installation, after maintenance and after uninstalling:

```powershell
powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File .\snapshot-windows-developer-install.ps1
```

Save each JSON result alongside its trial. The snapshot reads the installation paths, the shortcut target, the bundle manifest hash, both registry scopes for the development TIP, and the tested account's input-method settings. Compare snapshots to check for unintended changes. A registry entry alone does not demonstrate that TSF can load and commit text.

## Evidence to record

| Trial | Observation required |
| --- | --- |
| New install | First decline UAC and confirm the product was not installed or registered. Rerun and confirm the installer’s identity and protected placement, the Start menu entry, and a working Editor under the ordinary account. Record Windows language and default input settings before installation and after it returns. |
| Editor and registered TSF | Edit and save a representative graph, grant its required permissions, and save the IME configuration. Select the development IME explicitly. Use actual keys in a test document and verify conversion and committed text. Close the Editor and check that the saved configuration remains usable. Exercise protected input with synthetic text only. |
| Update and retry | Test rerunning the same installer and updating from an earlier installer. Capture behavior while Editor or a process using the TSF DLL is active. Make the package updatable through normal documented steps. Use a controlled failure in the disposable guest to verify that installed files and TSF registration recover together. Retry from that state. |
| Data and permissions | Record hashes of test settings, graphs, dictionaries and permission state around update and removal. Reopen the data and verify content. A changed package must still require consent. Keep secret values and input text out of diagnostic logs. |
| Uninstall | Verify that development registrations, files and shortcuts are removed, the existing Windows input methods still work, and user data and shared dependencies remain. Compare with the baseline. |
| Safety regressions | Tie the exact package to the Windows CI security results. Verify actual process exit, isolation, permission denial and revocation, and protected input in the paths used by the installed application. |

Record the Windows build, architecture, account privilege, package version, source commit, hash and result for each trial. Keep failures, skipped cases and simulations visible in the record. The issue requires results from an actual dedicated Windows test installation.

## Follow-up on a Windows installation without WebView2

The dedicated test of a Windows installation with no Evergreen Runtime is deferred. The existing CI regression still checks the install guidance and safe stop when the Runtime is unavailable to the probe. For the later real-environment trial, start from an image that has never received the Runtime and pass both `-RequireClean` and `-RequireWebView2Absent`. Inspect the guidance, process exit and state before installing Evergreen through Microsoft's official download. Then verify that the Editor starts.
