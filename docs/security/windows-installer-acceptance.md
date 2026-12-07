# Windows developer installer acceptance

This checklist supplies the acceptance evidence for the development-only Windows x64 installer in [#306](https://github.com/pitapa79/DIY_IME/issues/306). The existing [ZIP validation](windows-application-distribution.md) remains a separate CI check.

## Dedicated test Windows installation

Start from a clean Windows x64 machine or VM that can be reset. Use a regular test account, with no personal IME data. Keep a baseline snapshot or equivalent recovery point. For the missing-Runtime check, start from an image that has never received the Evergreen Runtime. A process override and removing the Runtime from an existing Windows installation do not establish this baseline. Check the baseline before running Windows Update or allowing software to install the Runtime.

Copy only the acceptance script and the exact installer artifacts to the guest. From its ordinary account, run the read-only check using the built-in PowerShell:

```powershell
powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File .\check-windows-installer-baseline.ps1 -RequireClean
```

Keep its JSON output with the Windows image provenance and installer SHA-256. The script checks commands, common install locations, installed-product entries, the current account's elevation, WebView2 environment overrides and [Microsoft's documented Runtime registration entries](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution#detect-if-a-webview2-runtime-is-already-installed). Supply the provenance of the clean Windows image as evidence that the guest has no developer tools. The script’s local observations cannot establish that a portable tool is absent from every directory.

## Evidence to record

| Trial | Observation required |
| --- | --- |
| Runtime absent, then available | Capture the installer or launcher’s install guidance and safe stop. Verify the state of product files, registration and running processes at the failure point. Install the official Evergreen Runtime as the operator, then record the new Runtime version and successful Editor startup. |
| New install | First decline UAC and confirm the product was not installed or registered. Rerun and confirm the installer’s identity and protected placement, the Start menu entry, and a working Editor under the ordinary account. Record Windows language and default input settings before installation and after it returns. |
| Editor and registered TSF | Edit and save a representative graph, grant its required permissions, and save the IME configuration. Select the development IME explicitly. Use actual keys in a test document and verify conversion and committed text. Close the Editor and check that the saved configuration remains usable. Exercise protected input with synthetic text only. |
| Update and retry | Test rerunning the same installer and updating from an earlier installer. Capture behavior while Editor or a process using the TSF DLL is active. Make the package updatable through normal documented steps. Use a controlled failure in the disposable guest to verify that installed files and TSF registration recover together. Retry from that state. |
| Data and permissions | Record hashes of test settings, graphs, dictionaries and permission state around update and removal. Reopen the data and verify content. A changed package must still require consent. Keep secret values and input text out of diagnostic logs. |
| Uninstall | Verify that development registrations, files and shortcuts are removed, the existing Windows input methods still work, and user data and shared dependencies remain. Compare with the baseline. |
| Safety regressions | Tie the exact package to the Windows CI security results. Verify actual process exit, isolation, permission denial and revocation, and protected input in the paths used by the installed application. |

Record the Windows build, architecture, account privilege, package version, source commit, hash and result for each trial. Keep failures, skipped cases and simulations visible in the record. The issue requires results from an actual dedicated Windows test installation.
