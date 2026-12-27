# Experimental MO2 Read-Only One-Time Package

This document describes the isolated, manually triggered Windows x64 package
workflow for the experimental read-only Mod Organizer 2 (MO2) profile viewer.

## Scope and isolation

- Compiles the unchanged `src-tauri/examples/mo2_readonly.rs` and
  `src-tauri/src/mo2_source/{mod.rs,read.rs}` through a minimal standalone
  Cargo manifest (`src-tauri/crates/mo2-readonly-package/Cargo.toml`) whose
  only runtime Windows dependency is the already-locked `windows-sys` crate.
- Does not compile Tauri, the frontend, SQLite, `3dmloader.dll`, the GMM
  desktop app, `gmm-cli`, the MSI installer, or the updater.
- Does not modify ordinary CI routes (`.github/workflows/ci.yml`), release
  publishing (`.github/workflows/release.yml`), or any ZIP work.
- Does not create GitHub Releases, git tags, updater manifests, new secrets,
  or new repository settings.

## Generation controls

`.github/workflows/mo2-readonly-package.yml` is strictly manual:

- Trigger: `workflow_dispatch` only, with no user inputs (no user-provided
  refs, scripts, paths, or overrides).
- Operator and source gate (enforced fail-closed before checkout):
  - `github.event_name == 'workflow_dispatch'`
  - `github.repository == 'Derek-X-Wang/gmm'`
  - `github.ref == 'refs/heads/main'`
  - `github.actor == github.repository_owner` and
    `github.triggering_actor == github.repository_owner`
- Permissions: `contents: read` only, with `persist-credentials: false` on
  checkout and zero secrets referenced.
- Exact source pin check: before building,
  `.github/scripts/mo2-readonly-package/stage-and-verify.ps1` verifies a
  clean working tree at `GITHUB_SHA`, exact SHA-256 digests of the reviewed
  reader, example, standalone `Cargo.toml`, launcher files, `README.txt`, and
  `LICENSE`, plus the locked `windows-sys` / `windows-targets` /
  `windows_x86_64_msvc` versions and checksums in `src-tauri/Cargo.lock`.
- Pre-upload verification on the exact staged `mo2_readonly.exe` and staged
  launcher (with a system-only `PATH`):
  - Static CRT and no GUI/GMM DLL imports (`dumpbin /imports`).
  - Synthetic healthy, missing-list, and mismatched-list profiles with exact
    stdout and byte-for-byte unchanged input verification.
  - Synthetic refusals (missing profile, traversal, unsafe row, redirected
    directory) verifying path-free refusal text and unchanged input bytes.
  - Launcher tests verifying explicit instance/profile requirement, literal
    handling of shell metacharacters (`&`, `(`, `)`, `%TEMP%`, `!VAR!`, `;`,
    `$HOME`), and safe refusal of quote/backslash/command-injection inputs
    with zero execution and unchanged input bytes.
  - Exact 6-file package allowlist verification before upload.

## Package contents

The uploaded artifact (`mo2-readonly-once-windows-x64`, 7-day retention,
existing public-repo authenticated GitHub download) contains only:

1. `mo2_readonly.exe` — standalone Windows x64 executable (static CRT).
2. `run-mo2-readonly.cmd` — double-click wrapper that invokes Windows
   PowerShell on `run-mo2-readonly.ps1` without reading or expanding user
   input in `cmd.exe`.
3. `run-mo2-readonly.ps1` — launcher requiring explicit instance and profile
   values and passing them verbatim as Win32 literal arguments.
4. `README.txt` — plain-text inert instructions and privacy/limit notes.
5. `LICENSE` — verbatim GPL-3.0-or-later license text.
6. `SOURCE_REVISION.txt` — exact repository, git commit SHA, tree SHA,
   workflow run reference, source SHA-256 pins, and packaged file SHA-256
   digests.

## Disabling future generation

Immediately after the single authorized generation completes and the artifact
is downloaded, disable future generation using either or both steps:

1. **Immediate disable (reversible via GitHub Actions UI or CLI):**
   - CLI: `gh workflow disable mo2-readonly-package.yml --repo Derek-X-Wang/gmm`
   - UI: Open **Actions** -> **mo2-readonly-once-package** -> `...` menu ->
     **Disable workflow**.
2. **Permanent removal from `main` (recommended once the trial concludes):**
   - Open a small follow-up PR removing
     `.github/workflows/mo2-readonly-package.yml` (and, if no longer needed,
     `.github/scripts/mo2-readonly-package/`,
     `src-tauri/crates/mo2-readonly-package/`, and this document).

## Recall limitations

- **Artifact deletion / 7-day expiry stops future downloads only.** Deleting
  the artifact early (Actions run page or
  `gh api -X DELETE /repos/Derek-X-Wang/gmm/actions/artifacts/<artifact-id>`)
  or waiting for the 7-day retention period removes the archive from GitHub
  Actions, but **cannot recall copies already downloaded**.
- **Public repository visibility.** Because `Derek-X-Wang/gmm` is a public
  repository, any logged-in GitHub user can download a GitHub Actions
  artifact during the window between upload and deletion/expiry.
- **No remote kill switch.** The packaged `mo2_readonly.exe` is an offline,
  unsigned, read-only binary with no network access, telemetry, or revocation
  mechanism; deleting the artifact does not disable copies already on disk.
- **Public workflow logs.** Workflow run logs remain publicly readable until
  GitHub Actions log retention expires or logs are manually deleted. The
  workflow runs only on synthetic generated fixtures and never touches or
  logs real MO2 data.
