# GMM CLI

`gmm-cli` lets a local agent inspect GMM, apply Mods discovered elsewhere,
and inspect, install, reopen or select an EXE for an ordinary local game ZIP.
It can also inspect a single explicitly selected GMM backup archive and preview
an explicitly requested reinstall. A reviewed full GMM backup can also be
reinstalled into an explicitly chosen fresh installation child.

GMM performs no Mod search by design. Discovery on a Source is the caller's
job; GMM applies the discovered Mod by URL or submission ID.

The Windows MSI installs `gmm-cli.exe` beside `GMM.exe`, by default at
`%ProgramFiles%\GMM\gmm-cli.exe` (normally
`C:\Program Files\GMM\gmm-cli.exe`). If you choose a different install
directory, use `gmm-cli.exe` in that directory.

Configure the agent's executable path once with this full path. The installer
does not modify `PATH`: an agent can invoke the installed executable directly,
without elevation to edit `PATH` or leaving a `PATH` entry after uninstall.
For example, in PowerShell (close the GMM window first):

```powershell
& "$env:ProgramFiles\GMM\gmm-cli.exe" status
```

The CLI is built afresh with each app bundle and carries the same Windows
product/file version as the app. For development, build it with
`cargo build --workspace` from `src-tauri/`. To build a Windows MSI from source,
use `pnpm tauri build --config src-tauri/tauri.bundle.conf.json`; release and
installer CI use this same packaging config. It prepares Tauri's
target-triple-suffixed sidecar, which the MSI installs as `gmm-cli.exe`.

Every invocation prints one JSON object on one line. Success is
`{"ok":true,"result":{...}}`; failure is
`{"ok":false,"error":{"kind":"other","message":"..."}}`.
Errors reuse GMM's command-error classification, including
`invalidActiveVariant` and `alreadyRunning`. Exit statuses follow the probe:
0 success, 1 invalid usage, 2 operation failure or refusal.

`--data-dir PATH` defaults to the same resolved OS data directory plus `GMM`
as the app. Profile commands attempt to take that directory's instance lock;
close the GMM window first. Usage errors are returned before state is opened.
The `catalog`, `preset-plan`, `preset-apply-review`, `preset-rename-plan` and `preset-capture-plan` commands require the
existing database and instance lock, open both read-only, and refuse missing,
stale, or WAL-mode stores without creating a profile, running migrations, or
detecting game paths. Confirmed Preset rename and capture use the same prerequisites.
The ordinary ZIP commands use explicit local paths and do not resolve or lock
a profile. The two previews accept `--data-dir` for compatibility and ignore
it; `zip-install`, `zip-show`, `zip-select-plan`, `zip-select`,
`zip-archive-show`, `zip-archive-installed-show`, `zip-paired-installed-show`,
`zip-archive-select-plan`, `zip-archive-select`, `zip-paired-select-plan`,
`zip-paired-select`, `zip-paired-save-collisions`, `zip-reinstall-plan` and `zip-reinstall` refuse it.

The CLI refuses both lock contention and lock I/O failures. The window app
deliberately fails open on lock I/O failures (for example, an unopenable lock
file during antivirus interference), logging the failure and starting without
a lock. It still refuses detected contention. The shared lock therefore does
not guarantee exclusion when the app has started without it; close that app
before using the CLI against the same data directory.

| Command | Required options | Result |
| --- | --- | --- |
| `games` | None | Supported Games, detected paths, configured install paths |
| `catalog` | Optional `--game CODE` | Known Game codes, configured-path flags, saved Preset IDs and recorded enabled Mod/Variant IDs |
| `preset-plan` | `--game CODE --preset-id ID` | Preview recorded enabled and Variant states before and after a saved Preset |
| `preset-apply-review` | `--game CODE --preset-id ID` (optional `--expected-review-sha256 HEX`) | Read-only review of recorded Preset apply steps and a reread pin |
| `preset-rename-plan` | `--game CODE --preset-id ID --name NAME` | Read-only review of a saved Preset's new name |
| `preset-rename` | `--game CODE --preset-id ID --name NAME --confirm-plan HEX` | Confirmed rename of the reviewed saved Preset |
| `preset-capture-plan` | `--game CODE --name NAME` | Read-only review of the current recorded Mod and Variant state for a new Preset |
| `preset-capture` | `--game CODE --name NAME --confirm-plan HEX` | Confirmed creation of a new saved Preset and its captured entries |
| `mods` | Optional `--game CODE` | Mods with enabled state, Variants, active selection |
| `importer` | `--game CODE` | Installed version, installed Origin, Importer Pin |
| `status` | None | All attention reports and `safeToProceed` |
| `variants` | `--mod-id ID` | Variants and active selection |
| `conflicts` | `--game CODE` | Conflicting hashes and contributing Mods |
| `import` | `--game CODE --source URL_OR_ID` | Imported GameBanana Mod |
| `import-zip` | `--game CODE --archive PATH --name NAME` | Imported local Mod |
| `zip-inspect` | `--archive PATH` | Ordinary ZIP inventory and EXE candidates |
| `zip-archive-show` | `--archive PATH` | Independently verified GMM archive payload and reinstall requirements |
| `zip-reinstall-plan` | `--archive PATH --destination NEW_CHILD` (save-only also requires `--game-archive PATH`) | Read-only literal reinstall layout, destination observation and supported full-backup confirmation |
| `zip-reinstall` | `--archive PATH --destination NEW_CHILD --confirm-plan HEX` (paired save-only also requires `--game-archive PATH --save-destination RELATIVE`) | Confirmed fresh full or explicitly paired reinstall |
| `zip-install-plan` | `--archive PATH --parent PATH` (optional `--expected-sha256 HEX`) | Inventory and proposed fresh installation location |
| `zip-install` | `--archive PATH --parent PATH --install-id ID --confirm-plan HEX` | Confirmed fresh ordinary ZIP installation |
| `zip-show` | `--installation PATH` | Reopened ordinary ZIP receipt and current selection |
| `zip-archive-installed-show` | `--installation PATH` | Current verified full-reinstall inventory and archive choice |
| `zip-paired-installed-show` | `--installation PATH` | Current verified paired reinstall inventory, including imported save files |
| `zip-paired-save-collisions` | `--archive PATH --expected-sha256 HEX --installation PATH --save-destination RELATIVE` | Read-only observed existing paths in the exact current imported save subtree |
| `zip-archive-select-plan` | `--installation PATH --candidate PATH` | Read-only review of one eligible full-reinstall EXE |
| `zip-archive-select` | `--installation PATH --candidate PATH --confirm-plan HEX` | Create and verify one isolated archive choice |
| `zip-paired-select-plan` | `--installation PATH --candidate PATH` | Read-only review of one eligible paired-reinstall game EXE |
| `zip-paired-select` | `--installation PATH --candidate PATH --confirm-plan HEX` | Create and verify one isolated paired choice |
| `zip-select-plan` | `--installation PATH --candidate PATH` | Read-only review of one exact initial EXE choice |
| `zip-select` | `--installation PATH --candidate PATH --confirm-plan HEX` | Confirmed initial choice and verified selection |
| `adopt` | `--game CODE --from PATH --name NAME` | Adopted folder Mod |
| `enable` | `--mod-id ID` | Updated Mod |
| `disable` | `--mod-id ID` | Updated Mod |
| `set-variant` | `--mod-id ID --variant-id ID` | Updated Mod |
| `launch` | `--game CODE` | Completed Game Session |

Game codes are `gimi`, `srmi`, `zzmi`, `wwmi`, `himi`, and `efmi`.
Options may appear before or after the command. Duplicate, unknown, and missing
options are usage errors. Mod operations infer the Game from the persisted Mod.
Game paths and Model Importers are configured in the window; installing an
Importer, browsing Sources, recovery actions, and other window operations are
outside this command surface.

## Inspect the saved Game and Preset catalog

```powershell
gmm-cli catalog
gmm-cli catalog --game gimi
```

The catalog reads the shared database only. Every supported Game has its
stable code, display name, configured-path flag, and saved Presets in name/ID
order. No install path is exposed or validated. The following is an
illustrative generated result for a single Game:

```json
{"ok":true,"result":{"games":[{"code":"gimi","displayName":"Genshin Impact","installPathConfigured":true,"presets":[{"id":"01ARZ3NDEKTSV4RRFFQ69G5FAV","game":"gimi","name":"Example","createdAt":"2026-01-01T00:00:00Z","modCount":1}],"recordedEnabledMods":[{"modId":"01ARZ3NDEKTSV4RRFFQ69G5FAW","activeVariantId":null}]}],"activePresetTracked":false}}
```

Presets are saved snapshots, and GMM does not store an active Preset ID.
`recordedEnabledMods` lists the database's enabled flags and recorded Variant
IDs in Mod-ID order. Recovery or deployment drift can make those flags
uncertain; the catalog performs no filesystem inspection. An initialized
profile can have empty Preset and Mod lists. For a missing profile, open and
close GMM first or supply the existing `--data-dir`. Ordinary ZIP installation
receipts are separate and do not appear in this catalog.

## Preview a saved Preset

```powershell
gmm-cli preset-plan --game gimi --preset-id 01ARZ3NDEKTSV4RRFFQ69G5FAV
```

Use a Game code and saved Preset ID from `catalog`. The command returns a
read-only recorded-state preview in one database snapshot, sorted by Mod ID.
The complete Preset enables its captured Mods with their saved Variant
selections. A captured null selection clears the current Variant. Mods
absent from the Preset are disabled and retain their recorded Variant.

Illustrative generated result:

```json
{"ok":true,"result":{"game":"gimi","presetId":"01ARZ3NDEKTSV4RRFFQ69G5FAV","previewOnly":true,"recordedStateOnly":true,"deploymentChecked":false,"mods":[{"modId":"01ARZ3NDEKTSV4RRFFQ69G5FAW","before":{"enabled":false,"activeVariantId":null},"after":{"enabled":true,"activeVariantId":"01ARZ3NDEKTSV4RRFFQ69G5FAX"}}]}}
```

The preview refuses an unavailable Preset, a missing or wrong-Game Mod,
invalid current or captured Variant, recorded session or launch, unresolved
Library recovery, or missing recorded install path. It shares the desktop's
recorded target planner but cannot establish whether the Mods directory,
Library files, or deployed Junctions are consistent. No detection, conflict
scan, process inspection, deployment or mutation takes place. The output
does not authorize or guarantee a future apply; applying remains a separate
desktop operation with its own validation and recovery checks.

## Review recorded Preset apply steps

```powershell
gmm-cli preset-apply-review --game gimi --preset-id 01ARZ3NDEKTSV4RRFFQ69G5FAV
gmm-cli preset-apply-review --game gimi --preset-id 01ARZ3NDEKTSV4RRFFQ69G5FAV --expected-review-sha256 REVIEWED_SHA256
```

The review uses the existing profile's lock and one read-only database
snapshot. It returns the resolved `database`, saved `preset`, recorded
`installPath`, and `mods` sorted by Mod ID. Each Mod includes the same
`before` and `after` state as `preset-plan`, its recorded name, Library
path, Junction name, Variants, and ordered `steps` within that Mod.
An unchanged enabled member has no steps. A changed member has
`setEnabled` false, `setActiveVariant` (including a captured null to clear
the Variant), and `setEnabled` true. An absent member has a `setEnabled`
false step even if it is already recorded disabled. The Mod-ID order is
for review only.

The result has `previewOnly: true`, `recordedStateOnly: true` and
`deploymentChecked: false`. It includes a `reviewSha256` digest binding
the resolved database path and identity, the saved Preset, recorded
install path, and reviewed Mod data and steps. Supply this digest as
`--expected-review-sha256` (64 hexadecimal digits) to reread the same
recorded evidence. A matching reread returns the review again. A changed
review or unavailable evidence refuses with exit 2 and no result. The
same recorded recovery and session refusals as `preset-plan` apply.
Malformed options return exit 1 before opening the profile.

The pin carries no authorization to apply. Both invocations are read-only
previews and perform no deployment checks, recovery, path detection or
Mod changes. `--confirm`, `--confirm-plan`, `--dry-run` and
`--allow-attention` are invalid on this command. `preset-plan` retains its
existing output and behavior.

## Rename a saved Preset

```powershell
gmm-cli preset-rename-plan --game gimi --preset-id 01ARZ3NDEKTSV4RRFFQ69G5FAV --name "New name"
gmm-cli preset-rename --game gimi --preset-id 01ARZ3NDEKTSV4RRFFQ69G5FAV --name "New name" --confirm-plan REVIEWED_SHA256
```

Review the plan's resolved database, current Preset, normalized new name,
`noOp` flag and `confirmationSha256`. Pass the reviewed digest to the second
command with the same resolved profile, Game, ID and normalized name.
Confirmation binds the database's path and filesystem identity, the current
Preset record and its captured Mod/Variant IDs, and the requested name.
The command refuses changed evidence, unavailable Presets and occupied names
in the same Game. Names use the desktop's normalization and case-sensitive
uniqueness. An unchanged normalized name succeeds with `changed: false`.

The confirmed rename rechecks the current record inside a SQLite writer
transaction and returns the saved Preset and `changed` flag. It edits only
the Preset name, preserving all captured entries and other metadata. It
never applies a Preset, checks deployment, cleans recovery records, creates
a profile, or runs migrations. The confirmation describes current state and
has no persisted history or one-time receipt.

## Capture a new saved Preset

```powershell
gmm-cli preset-capture-plan --game gimi --name "Current setup"
gmm-cli preset-capture --game gimi --name "Current setup" --confirm-plan REVIEWED_SHA256
```

Review the resolved database, Game, normalized name and recorded `mods` list.
Each Mod has its ID, enabled flag, active Variant ID (possibly null), and
recorded Variant IDs. The new Preset captures exactly the enabled Mods with
their recorded active Variant IDs, including null selections and empty setups.
The same name normalization and case-sensitive per-Game uniqueness as desktop
capture apply. Pending Library relocation, enabled transitions and unknown
enabled states cause refusal, as in desktop capture.

Pass the plan's `confirmationSha256` with the same Game, profile and name.
Confirmation rechecks the database path and filesystem identity, recorded Mod
and Variant state and name availability inside a SQLite writer transaction,
then uses the desktop capture operation. It returns the new `preset` (with
its persistent ID) and `entries` (a map of captured Mod IDs to Variant IDs or
null). An occupied name, including a repeat of a successful capture, is
refused. Capture reads recorded state only and creates only the new saved
description. It neither checks deployment nor changes a Mod, applies a Preset,
runs recovery or migrates the profile.

## Inspect a GMM backup archive (Windows)

```powershell
gmm-cli zip-archive-show --archive "C:\Test\backup.zip"
```

Supply the exact full local NTFS path of one existing GMM archive ZIP. The
command freshly reads the held file, validates the bounded ZIP structure,
exact version-1 GMM manifest, every declared directory/file, byte count and
file digest, and rechecks the same held source before returning. Relative
layout is the archive's literal `game` and `save` paths. The ordinary ZIP
normalizer is a separate command. An original ordinary game ZIP, a receipt,
a claim, an incomplete-name file or malformed/unsupported GMM archive is
refused. The input file limit is 64 MiB; existing archive entry, expanded
payload, path and manifest budgets also apply.

The result contains `sourcePath`, `archiveSha256`, `manifestVersion`, `mode`
(`game_and_save` or `save_only`), `gameRoot`, `saveRoot`, `directories`,
`files`, `saveOrigin`, `saveOriginEvidence`, `saveRelativePath`,
`requiresSeparateGameZip` and
`reinstallRequirements`. The layout is a bounded inventory of archive-relative
paths. No save bytes, original absolute save path or game identity are exposed.

| Archive declaration | `saveOrigin` | Reinstall requirement |
| --- | --- | --- |
| Full game, null save root | `noneDeclared` | New installation folder; consider any other saves separately. |
| Full game with save under `game/` | `inGame` | New installation folder; `saveRelativePath` identifies the included path relative to `game`. |
| Full game with separate `save` root | `external` | New installation folder and a separate safe save destination; this restoration shape is unsupported by the current full-archive reinstall experiment. |
| Save-only archive | `unknown` | Separate original game ZIP, new installation folder, explicit save destination or skip, and separate layout/collision/compatibility review. |

`saveOriginEvidence` is `manifestDeclaration` for full archives and `unknown`
for save-only archives. It describes the archive schema alone.

All successes report `assessment: "archivePayloadVerified"`, `readOnly: true`,
`payloadVerified: true`, `provenance: "artifactOnly"` and
`completionEvidence: "notAssessed"`. The manifest declares the payload and
layout; its digest proves consistency of the inspected bytes. Local pending,
completion and session records are outside this one-file inspection. Even a
readable ZIP next to a pending record can be internally consistent while its
operation remains unproven. `currentSaveState` and `compatibility` are
`unknown`, `sessionState` is `notAssessed`, `removalAuthority` is false, and
`destinationAssessment` is `notChecked`. There is no restore, overwrite,
installation, launch, removal or confirmation token. Review any future
reinstall against fresh explicit evidence and a new destination.

This query accepts only `--archive`. It opens no profile, lock, settings,
receipt, history or destination and creates no files. It rejects `--data-dir`,
mutation flags and extra options before opening state. Standard JSON and exit
statuses apply. Operation errors include `unsupportedPlatform`,
`zipSourceUnavailable` (missing, inaccessible, unsafe or writer-held file),
`zipArchiveRejected` (including invalid/unsupported format, incomplete names,
and size limits), and `zipSourceChanged` (held source recheck failed). A failure
returns no result; preserve the archive and any incomplete evidence.

## Preview an explicit reinstall (Windows)

```powershell
gmm-cli zip-reinstall-plan --archive "C:\Test\full-backup.zip" --destination "C:\Test\zip-install-01ARZ3NDEKTSV4RRFFQ69G5FAV"
gmm-cli zip-reinstall-plan --archive "C:\Test\save-backup.zip" --game-archive "C:\Test\original.zip" --destination "C:\Test\zip-install-01ARZ3NDEKTSV4RRFFQ69G5FAV" --save-destination "wrapper/saves"
```

The command is inherently read-only. Supply one exact full local NTFS GMM
backup ZIP and one exact prospective `zip-install-<canonical uppercase ULID>`
child under an existing parent. The parent must be outside existing installs
and stages. The child, corresponding stage and attempt names must all be
provably absent when inspected. No directory or name is reserved. Existing
or uncertain destinations are refused. Optional `--expected-sha256 HEX` pins
the backup bytes to a previously observed digest.

A full backup supplies its own literal `game` payload. An included in-game
save stays at its declared relative location. A separately archived external
save yields a limited preview (`externalSaveUnsupported`) of the game layout
and a requirement to establish safe external save handling independently.
With no declared save, other saves may still exist. Separate original game
or save choice options on a full backup are refused.

A save-only backup requires `--game-archive PATH`, the separately selected
original ordinary game ZIP. Optional `--expected-game-sha256 HEX` pins its
bytes. The original is checked and its literal payload read, including any
outer directory and normally filtered entries. The same read-only literal
layout and combined-budget checks as the existing reinstall experiment apply.
An ordinary extraction preview may differ from that layout. The save backup
origin remains unknown, even when an explicit placement is chosen.

- `--save-destination RELATIVE` describes a caller-selected relative path
  beneath the new child's `content` directory. The original game payload
  must leave this path absent, including case-insensitive aliases and files
  above it. The combined inventory must fit the existing bounds. The physical
  or game-specific save location still needs independent verification.
- `--save-choice skip` describes the original game payload alone. The selected
  backup and any externally managed save must be preserved.
- `--save-choice external` returns a limited game-only preview and explains
  that external save restoration is unsupported. No external save path is
  accepted or accessed.
- With neither option, `saveChoiceRequired` describes only the original game
  inventory and explicitly requires a save decision. No save is selected by
  default. Supplying both options is a usage error.

The nested `archive` contains the same verified artifact information as
`zip-archive-show` before its CLI assessment fields. `originalGameSource` and
`originalGameSha256` describe the explicit original when supplied.
`contentDirectories` and `contentFiles` are literal paths relative to the
prospective `content` directory. `layoutAssessment`, `saveAssessment`,
`saveDestinationRelative` and `requirements` describe exactly what was checked
and what remains unknown. `literalLayoutVerified` establishes an inventory
and absence of literal payload collisions for the chosen route. It cannot
establish that a game actually uses the proposed save path or that the save
is compatible. The held source bytes are rechecked and destination absence
observed again before returning.

All successful previews have `assessment: "reinstallPreviewOnly"`,
`readOnly: true`, `payloadVerified: true`, `destinationAssessment:
"absentAtInspection"`, `destinationReserved: false`, `actionable: false`,
`restoreAuthority: false`, and `removalAuthority: false`. `compatibility` and
`currentSaveState` are `unknown`. `completionEvidence` and `sessionState` are
`notAssessed`. The preview makes no local history or current-game assessment.
The command rejects profile, mutation and history options before any state
opens. No install, restore, receipt, settings, profile, external save or other
write occurs. Errors contain no preview result. Standard JSON and exit statuses
apply.

A full backup with an included in-game save or no declared save returns
`executionSupported: true`, `scope: "fullGmmArchiveReinstallV1"`, the exact
`stagePath` and `attemptPath`, `requiresConfirmation: true`, and a
`confirmationSha256` for the reviewed backup, native source and parent
identities, destination, mode and literal layout. An explicitly paired
save-only backup and original game ZIP with a collision-free relative save
placement also returns a confirmation, with scope
`pairedGmmSaveOnlyReinstallV1` and both sources bound by exact native identity
and SHA-256. Unchosen, skipped and external-save routes return
`executionSupported: false` with no confirmation token.

## Confirm a full backup reinstall (Windows)

Review the full backup and the explicitly chosen **new** child in
`zip-reinstall-plan`. Check the literal paths and save disposition, then supply
the exact same backup and destination and the returned 64-digit digest.

```powershell
gmm-cli zip-reinstall --archive "C:\Test\full-backup.zip" --destination "C:\Test\zip-install-01ARZ3NDEKTSV4RRFFQ69G5FAV" --confirm-plan REVIEWED_SHA256
```

For a full GMM backup, the command accepts exactly the archive, destination
and confirmation. The backup must declare an included in-game save or no
selected save. Separate original-game and save-placement options are refused
for full backups; profile and mutation options are refused for either route. No separate external save is opened or changed.
The archive declaration establishes only the included layout; current save
locations and game/save compatibility remain unknown.

The command independently rebuilds the review from the current held native
source and parent identities and verified archive bytes. It refuses changed
inputs, unsafe or occupied names, and mismatched consent before creating
anything. After confirmation it creates the exact reviewed attempt record
exclusively to deny replay, stages the literal full-archive payload using the
existing archive reinstall writer, and publishes the new child with the
existing no-replace rename. A successful result (`reinstalledAndReopened`,
`payloadVerified: true`, `receiptReopened: true`) follows independent readback
of the full archive copy, content inventory and installation receipt. The
original backup and previous files are preserved. The existing receipt
convention retains sole candidate metadata; no optional EXE choice, launch,
profile setting or registration is performed. The ordinary `zip-show` and
`zip-select` entry points continue to refuse archive-install receipts.

A mismatch is `zipPlanChanged`; an already occupied reviewed name is
`zipDestinationOccupied`. If publication or readback fails after the claim
stage is reached, `zipInstallUncertain` reports that the exact attempt, stage
or final child may exist. Existing children are never replaced, including
late collisions. Preserve and inspect those paths and the backup before any
new review. The command attempts no alternative location or automatic retry.
All operation errors use exit code 2 and contain no success result.

## Confirm a paired save-only reinstall (Windows)

```powershell
gmm-cli zip-reinstall-plan --archive "C:\Test\save-only.zip" --game-archive "C:\Test\original.zip" --destination "C:\Test\zip-install-01ARZ3NDEKTSV4RRFFQ69G5FAV" --save-destination "wrapper/saves"
gmm-cli zip-reinstall --archive "C:\Test\save-only.zip" --game-archive "C:\Test\original.zip" --destination "C:\Test\zip-install-01ARZ3NDEKTSV4RRFFQ69G5FAV" --save-destination "wrapper/saves" --confirm-plan REVIEWED_SHA256
```

Explicitly select two separate files and a new, absent installation child.
The preview verifies the literal layout and returns the confirmation for the
two exact source identities and bytes, relative placement, destination
identity, stage and denial-only attempt names. Review the paths and supply
the same options and digest. The confirmation freshly opens and checks both
sources, holds them through publication and rereads both retained copies,
the paired receipt and the complete content tree. The chosen save subtree
must be absent in the original game ZIP, including case aliases or files
above it. No existing save or destination is overwritten.

A successful result reports `reinstalledAndReopened`,
`scope: "pairedGmmSaveOnlyReinstallV1"`, `originalGameSource`,
`originalGameSha256`, the backup's `archiveSha256`,
`retainedGameArchivePath` (archive.zip), `retainedSaveArchivePath`
(save-archive.zip), the reviewed relative save destination and literal content
inventory. The existing paired receipt records the original game and imported
save identities, digests and explicitly chosen relative path. The receipt is
outside ordinary show/selection/Play and full-archive installed inspection.
Use the paired read-only inspection below to reopen that explicit route.
An EXE in the imported save subtree is excluded from recorded game candidates.

Save origin, actual save location, compatibility, and current session remain
unknown or unassessed. No latest-save suggestion is consumed and no external
save is opened or changed. Skip, external and unchosen routes remain read-only
previews; use the separate ordinary ZIP installation flow if installing without
an imported save. The paired result grants no launch, replay or removal
authority. Any failure after attempting publication is uncertain, so preserve
both originals and all reviewed paths; there is no alternate destination or
automatic retry.

## Compare a verified save backup with a confirmed paired installation (Windows)

```powershell
gmm-cli zip-archive-show --archive "C:\Test\another-save.zip"
gmm-cli zip-paired-save-collisions --archive "C:\Test\another-save.zip" --expected-sha256 REVIEWED_SHA256 --installation "C:\Test\zip-install-01ARZ3NDEKTSV4RRFFQ69G5FAV" --save-destination "wrapper/saves"
```

Choose the verified save-only backup and its displayed digest, one exact existing
paired installation, and the relative save destination recorded by that
installation. The reader reopens both retained ZIPs, receipt, claim and exact
current payload with the existing paired consistency checks. It independently
verifies and holds the incoming backup and refuses an archive inside the
installation, the wrong route or a different relative destination. Any missing,
changed, ambiguous or unavailable evidence, including an already-open writer,
refuses the comparison. An installation whose saved contents changed since the
confirmed restore is outside this supported route.

`observedPaths` lists only proven existing paths, with `incomingRelative`
relative to the incoming save root and `existingRelative` relative to the
installation content root. Assessments distinguish `matchingFileDigest`,
`differentFileDigest`, `existingDirectory`, `fileDirectoryConflict`,
`caseAlias`, `ancestorFile` and `ancestorCaseAlias`. A matching digest is still
an occupied file. Incoming paths with no observed existing path are omitted;
this is no proof of future availability, including alternate native aliases.
The explicit choices are `keepExistingAndSkip` (keep the entire current save
and import nothing) or `chooseAnotherSupportedDestination` (return to a new
explicit review, for example the existing fresh-child reinstall route).

No confirmation, write path, replacement, merge or actual import is provided.
The result does not assess game/save compatibility, historical provenance,
other current save locations, external profiles, or session state. Held handles
and repeat inventory checks support the current observation only; a later
operation requires independent new evidence. No restore or overwrite authority
is conveyed even if the observed list is empty.

## Inspect a confirmed paired save-only reinstall (Windows)

```powershell
gmm-cli zip-paired-installed-show --installation "C:\Test\zip-install-01ARZ3NDEKTSV4RRFFQ69G5FAV"
```

Supply the exact published child from an explicit original-game ZIP and
save-only backup reinstall. The view reopens the unchanged typed v1 receipt,
separately verifies private `archive.zip` (original game) and
`save-archive.zip` (GMM save-only backup), rederives the literal collision-free
layout using the recorded safe relative import path, and matches the retained
paired attempt. The exact current native root, parent, content and recorded
game candidate identities, file bytes, directories and root entries must
agree. A remaining stage, missing or unexpected entry, altered digest, unsafe
placement or mismatched receipt refuses inspection.

The result includes `scope: "pairedGmmSaveOnlyReinstallV1"`,
`assessment: "pairedInstallationVerified"`, `readOnly: true`,
`receiptReopened: true`, `payloadVerified: true`, `attemptMatched: true`,
`retainedGameArchivePath`, `retainedSaveArchivePath`, `originalGameSha256`,
`saveArchiveSha256`, `saveDestinationRelative`, and `contentDirectories` and
`contentFiles`. The `gameFiles` and `importedSaveFiles` arrays identify which
retained ZIP supplies each file in that exact layout. The directory inventory
also includes any ancestors needed for the explicit placement. `candidates`
contains only EXE paths outside the entire imported save subtree.
`excludedSaveCandidates` identifies EXEs inside it, including nested paths.
Even a sole legacy preselection is checked for consistency. Before an explicit
paired choice, `selected: null` and `selectionState: "unset"` apply.
`selectionSupported` is true only when a choice is unset and at least one
candidate is eligible. After verifying a paired choice the view reports that
path, `selectionState: "recorded"` and `selectionSupported: false`.
Full-archive choice and ordinary inspection retain their separate route
requirements.

This is a bounded current consistency observation. Original source paths are
recorded descriptions and are never opened. The existing v1 receipt does not
store historical identities for its own file, either retained archive copy,
or all payload objects. A same-byte replacement satisfying all current native
checks is indistinguishable for those objects. The view reports
`historicalIdentityVerified: false`; completion, original source state and
session state are unassessed. Actual save origin, compatibility and current
save state remain unknown. The file-origin arrays describe ZIP contents and
explicit import placement only. Play, replay, restore and removal authority
are unavailable. The command writes nothing, opens no external save or profile,
and accepts only the exact installation path. A refusal (exit 2) has no view
result.

## Record an explicit paired-reinstall game EXE choice (Windows)

```powershell
gmm-cli zip-paired-select-plan --installation "C:\Test\zip-install-01ARZ3NDEKTSV4RRFFQ69G5FAV" --candidate "wrapper/game.exe"
gmm-cli zip-paired-select --installation "C:\Test\zip-install-01ARZ3NDEKTSV4RRFFQ69G5FAV" --candidate "wrapper/game.exe" --confirm-plan <confirmationSha256>
```

Supply one exact eligible relative path from the paired-installed view, even if
only one EXE is eligible. The plan writes nothing and names `candidates`, the
explicit `candidate`, `selectionPath`, both retained archive digests and
`confirmationSha256` under `scope: "pairedGmmSaveOnlyInitialSelectionV1"`.
Review that plan and confirm the same path and digest. There is no automatic
choice or EXE fallback. A path within any portion of the imported save subtree
is ineligible.

Confirmation freshly reopens and holds the typed paired receipt, both retained
ZIP copies, matching denial-only attempt, literal inventory, native directory
and file identities and candidate through create and readback. Its digest
binds all those current objects, the exact path and private choice scope.
Any changed evidence refuses the confirmation; a same-byte replacement of a
currently bound object with a different identity invalidates the old plan.
The historical limitations of the paired view still apply before a plan is
made. The only created file is `zip-paired-selection-v1.json`, separate from
the full-archive and ordinary selection formats. It is create-only, never
replaced. Successful confirmation checks the exact new record and full current
installation again, returning `assessment: "pairedSelectionVerified"`,
`selected` and `selectionState: "recorded"`. Subsequent paired inspection
validates that record and reports the choice. Neither the legacy receipt
preselection nor the new record grants permission to start a program.

A changed review gives `zipPlanChanged`, a verified existing record gives
`zipSelectionOccupied`, and invalid or uncertain current evidence refuses
inspection and choice. If creation or later verification is uncertain, preserve
all files and inspect with `zip-paired-installed-show`; the command reports
`zipSelectionUncertain` and does not retry or clean up. The retained ZIPs,
payload, imported saves, original source paths and reinstall attempt are
preserved. An unexpected entry or changed save can prevent a later readback.
The result is a current consistency record, with historical identity, actual
save origin, compatibility and current session unassessed or unknown. There
is no Play, replay, restore or removal authority, profile access, or execution
of the candidate.

## Inspect a confirmed full-archive reinstall (Windows)

```powershell
gmm-cli zip-archive-installed-show --installation "C:\Test\zip-install-01ARZ3NDEKTSV4RRFFQ69G5FAV"
```

Supply the exact published child produced by `zip-reinstall`. The view uses
its existing v1 receipt, the private `archive.zip` copy and the retained
matching record of the reviewed attempt. It requires the exact native root,
parent and content identities, exact writer receipt schema, supported full
archive and declared save disposition, and literal content directory and file
inventory and bytes. It rederives every recorded EXE fingerprint and parent
identity, rechecks the held content, and refuses a remaining stage, missing or
unexpected root or payload entries, uncertain or changed evidence. The
recorded original source path is descriptive and is never opened. Older
experimental installations without the matching reviewed attempt, ordinary ZIP
and paired saves-only installations, and separately archived external saves
are outside this view.

The output contains `assessment: "archiveInstallationVerified"`,
`receiptReopened: true`, `payloadVerified: true`, `attemptMatched: true`,
`readOnly: true`, `contentDirectories`, `contentFiles`, `archiveCopyPath`,
`recordedSourcePath`, `archiveSha256`, `manifestVersion`, `scope`, and declared
save disposition. `candidates` lists exact EXE paths relative to `content`
outside any declared save subtree. `excludedSaveCandidates` lists the EXEs
inside that subtree. These are eligible paths for an explicit archive choice.
There is no automatic selection even for a sole candidate. The old archive
receipt's preselection is checked for consistency and never used as a choice.
Before an explicit choice, `selected` is null and `selectionState` is `unset`.
After a verified choice, the view reports its path, `selectionState: "recorded"`
and `selectionSupported: false`. `actionable`, `playSupported` and
`removalAuthority` remain false. The ordinary `zip-show`, `zip-select-plan`, `zip-select` and Play
keep their existing refusal for archive receipts.

This is a current consistency observation of the held bytes and recorded
identities. The existing receipt does not persist its own historical file
identity, the archive-copy identity or every non-EXE file identity; an exact
same-byte replacement of those objects cannot be distinguished from the
original. The attempt is denial-only and does not attest completion or grant
permission. The result reports `historicalIdentityVerified: false`,
`completionEvidence`, `originalSourceState` and `sessionState` as
`notAssessed`, and compatibility and current save state as `unknown`. The
caller must separately review and confirm an exact eligible path to record
a choice. The inventory and choice grant no launch, replay or removal authority. External saves are untouched.
The command accepts no profile, archive, candidate, confirmation or mutation
options; it writes no files. An error (exit 2) contains no view result.

## Record an explicit full-archive EXE choice (Windows)

```powershell
gmm-cli zip-archive-select-plan --installation "C:\Test\zip-install-01ARZ3NDEKTSV4RRFFQ69G5FAV" --candidate "wrapper/game.exe"
gmm-cli zip-archive-select --installation "C:\Test\zip-install-01ARZ3NDEKTSV4RRFFQ69G5FAV" --candidate "wrapper/game.exe" --confirm-plan <confirmationSha256>
```

Use the exact eligible path from the archive-installed view and pass the
preview's `confirmationSha256` after reviewing it. The preview writes nothing.
The confirmed command freshly holds and verifies the receipt, retained attempt,
archive copy, literal payload, directory identities and candidate. It binds
the confirmation to those current identities and bytes and creates only
`zip-archive-selection-v1.json`. A verified result reports
`assessment: "archiveSelectionVerified"`, `selectionState: "recorded"` and
`selected`. The separate record contains no ordinary selection or Play
authority. The immutable installation receipt, archive, payload and denial
attempt are preserved. No save subtree EXE is eligible, even when the old
receipt recorded it as the sole candidate.

A stale confirmation is `zipPlanChanged`. A verified existing choice is
`zipSelectionOccupied`. Malformed, substituted, incomplete or unexpected
evidence refuses inspection and selection. After attempted publication, a
failed readback or late collision reports `zipSelectionUncertain`. Preserve
the files and inspect with `zip-archive-installed-show`; the command makes no
automatic retry or replacement and supports no change of choice. The same
current exact-byte and identity checks apply on later inspection, so added
or modified save, setting or log files can make the view refuse. This is a
choice record for an as-restored folder, with no author, historical identity,
session ownership, app registration or launch proof. Both commands refuse
profiles, automatic selection, external and save-only restore routes.

## Ordinary local ZIP installation (Windows)

For an ordinary game ZIP, use the existing full, exact local NTFS paths of
the archive and chosen parent directory. Supply the parent explicitly. These
inspection and planning commands are intrinsically read-only. They work
independently of the profile and create no files, directories, lock, settings,
installation or receipt. None of the ordinary ZIP commands accepts
`--dry-run`, `--confirm` or `--allow-attention`. The previews continue to
ignore a supplied `--data-dir`; `zip-install`, `zip-show`, `zip-select-plan`
and `zip-select` refuse that option.

```powershell
gmm-cli zip-inspect --archive "C:\Test\game.zip"
gmm-cli zip-install-plan --archive "C:\Test\game.zip" --parent "C:\Test\Games"
```

Pass the inspection's `archiveSha256` as `--expected-sha256` on the plan
command when reviewing the same archive bytes in a separate invocation.
The optional value is 64 hexadecimal digits. Each command freshly inspects
the supplied ZIP. A plan also rechecks the inspected source and verifies that
the proposed installation, staging and attempt names are absent under the chosen
parent.

Successful previews contain `readOnly: true`, `sourcePath`, `archiveSha256`,
`directories`, `files` and `candidates`. Inventory paths are relative to the
would-be content directory after GMM's usual ZIP normalization. Candidates are
filenames ending in `.exe`, case-insensitive. Zero candidates means no proposed
EXE; multiple candidates would require a choice. `assessment` is
`inventoryValidated` for inspection or `freshDestinationAvailable` for a plan.
The plan also contains `parentPath` and `destination`, the proposed new child,
`stagePath`, `attemptPath`, `installId`, `confirmationSha256`, `scope`
(`ordinaryLocalZipInstallV1`) and `requiresConfirmation: true`.
`payloadVerified: false` indicates that this is header/inventory validation;
payload decompression, CRC validation, write permissions and program safety
remain unverified. Nothing is reserved. Each new review has a fresh ID.

Review the exact archive, inventory, parent, child and attempt paths. After
explicit agreement to this plan, supply its exact archive and parent paths,
canonical uppercase ULID from `installId`, and `confirmationSha256` as
`--confirm-plan`. For example, substituting the reviewed values:

```powershell
gmm-cli zip-install --archive "C:\Test\game.zip" --parent "C:\Test\Games" --install-id REVIEWED_ID --confirm-plan REVIEWED_SHA256
```

The installer rebuilds the plan from the current ZIP bytes and native source
and parent identities before accepting that confirmation. It rechecks the
plan with held handles before writing. The checksum binds the review; the
normal filesystem ownership checks still apply. The explicitly selected parent
is the only destination. The installer creates a private, create-only attempt
record there, stages and verifies the archive, and publishes the reviewed
child without replacement. The original ZIP is retained. The attempt record
remains in place after success or failure to prevent another publication under
the same confirmation, even if the installation child is moved.

A successful result has `installation`, `sourcePath`, `archiveSha256`,
`candidates`, `selected`, `installId`, `scope`,
`assessment: "installedAndReopened"`, `readOnly: false` and
`payloadVerified: true`. The final archive, content inventory, file
fingerprints and receipt were read back. A sole candidate is preselected;
otherwise `selected` is null. This verifies the installed bytes at that time
and does not assess the safety of executing any file.

There is no fixed size limit. The archive copy and the extracted content exist
together, so their combined size, in whole clusters plus a small allowance for
each file and directory, must fit on the chosen parent's volume and leave at
least 10% of the space available to the user free. This is measured when
planning, before the attempt record is written, before staging and again before
extraction. A measurement reserves nothing: another program can still use up the
space. Insufficient space, a failed measurement and a full volume are all
`zipSpaceUnavailable`, and nothing was published in any of these cases. The
message says whether nothing was written, or whether an attempt record and
unfinished stage were kept. Each entry must produce exactly the size that its
headers declare; excess data is refused before it is written.

Use the JSON error `kind` and exit code 2 for operation failures:

| Kind | Caller action |
| --- | --- |
| `unsupportedPlatform` | Use Windows with local NTFS paths. |
| `zipSourceUnavailable` | Supply the existing exact full path of a regular ZIP; close any writer. |
| `zipArchiveRejected` | Choose a supported ordinary ZIP (unambiguous headers, safe names, stored or deflate entries, at most 200,000 entries including directories). ZIP64 is supported; Deflate64, split and encrypted archives are not. GMM package envelopes are excluded. |
| `zipSpaceUnavailable` | Free space on the chosen parent's volume, or choose another parent. See the space rules above. |
| `zipSourceChanged` | Inspect again and review the newly reported digest before planning. |
| `zipParentRejected` | Choose an existing exact full directory outside prior installations and stages. |
| `zipDestinationOccupied` | Preserve existing entries. During install this may be a completed or interrupted attempt; inspect the exact reviewed paths before reviewing a different attempt. |
| `zipPlanChanged` | The confirmation no longer matches. Review the current inputs and scope again. |
| `zipInstallUncertain` | The attempt did not return a verified result. Its claim, stage or installation may exist. Preserve and inspect those paths. |

Repeating a consumed confirmation refuses rather than guessing whether it
succeeded, resuming it, cleaning it up or choosing another child. If an attempt
was never created and both destination names remain absent, the same confirmed
request can still begin its first attempt. Retain the attempt record and any
stage or final content after interruption. This protection depends on the
retained filesystem evidence. It cannot recover history removed outside GMM.
The standalone command has no profile, settings, Library, candidate selection
or launch effect. `import-zip` remains the Mod Library import command.

### Reopen an explicitly supplied installation

After a successful or interrupted install, use the exact `destination` from
its reviewed plan (or `installation` from its successful result):

```powershell
gmm-cli zip-show --installation "C:\Test\Games\zip-install-01ARZ3NDEKTSV4RRFFQ69G5FAV"
```

Supply the full, exact local NTFS path of one published child. This command
works without the original source ZIP, a GMM profile or a running window.
It does not inspect other children, the Library, or installation attempt
claims or stages.
It neither selects nor executes a candidate, and it creates no files, lock,
settings or database. The same applies to refusals.

The result contains `installation`, `installId` (the receipt's installation
child ULID), `sourcePath` and `archiveSha256` (recorded source information),
`candidates` (sorted recorded EXE paths relative to `content`), `selected`
(the current verified selection or null), and `selectionState` (`preselected`
for a sole candidate, `recorded` for a persisted multi-candidate choice,
`unset` otherwise). It also contains `assessment: "receiptReopened"`,
`readOnly: true` and `payloadVerified: false`.

`historicalSessionEnd` is an additive, read-only assessment of independently
reopened v1 Play records for this exact installation and selection:

| `assessment` | Historical evidence |
| --- | --- |
| `unknown` | No independently verifiable terminal evidence, including missing, partial, changed, unrecognized or contradictory records |
| `recordedNeverStarted` | Matching pending and NeverStarted terminal records with no start evidence |
| `recordedCompleted` | Matching pending and Completed terminal records. `independentStartRecorded` is true if a matching separate start record was also verified, and false for an intact terminal without one |

Both record stages must be proven absent. A present but unverifiable start
record produces `unknown`. The historical assessment carries no process
identity, current session state, success claim, or operation authority.

Reopening checks the private receipt, root/parent/content identities, the
recorded candidate inventory and, when selected, that candidate's identity,
ancestor identities and bytes. Unselected candidates are recorded paths.
The original archive, retained ZIP, other payload bytes and added files are
outside this verification. A reopened receipt provides current inspection
information only. Play, archive and uninstall require their own authority
and checks. Publication after an interrupted response remains uncertain
when the child or receipt cannot be reopened.

The error envelope and exit statuses are unchanged. In addition to
`unsupportedPlatform`, `zip-show` can return these operation failure kinds:

| Kind | Caller action |
| --- | --- |
| `zipInstallationPathRejected` | Supply the exact full published `zip-install-<ID>` child, rather than a parent, stage or claim. |
| `zipInstallationMissing` | The child could not be found. Preserve any attempt or stage. |
| `zipInstallationUnavailable` | The exact child could not be opened with the required local NTFS and private-directory policy. Its state is uncertain. |
| `zipInstallationUnsupported` | The receipt is for an archive or save import, outside ordinary ZIP inspection. |
| `zipReceiptMissing` | The installation receipt is missing. Preserve all evidence. |
| `zipReceiptMalformed` | The installation or selection receipt is malformed. Preserve it. |
| `zipReceiptStale` | A checked recorded identity, path, selection binding or selected EXE fingerprint differs or is missing. Preserve the installation. |
| `zipReceiptUnreadable` | The receipt, content or selection evidence could not be read or verified. Close any writer and retry if appropriate. |

A failure returns no selection or success result. Do not use an unreadable,
stale or missing result as proof of an unset selection or as consent to
retry installation, remove files or choose a different child.

### Select an initial EXE explicitly

For an ordinary installation with multiple recorded EXEs and an unset
selection, review the exact choice before confirming it:

```powershell
gmm-cli zip-select-plan --installation "C:\Test\Games\zip-install-01ARZ3NDEKTSV4RRFFQ69G5FAV" --candidate "bin/game.exe"
gmm-cli zip-select --installation "C:\Test\Games\zip-install-01ARZ3NDEKTSV4RRFFQ69G5FAV" --candidate "bin/game.exe" --confirm-plan REVIEWED_SHA256
```

Use the exact full installation child and the exact case-sensitive recorded
candidate path relative to `content`, including forward slashes. The plan
reopens the ordinary receipt, verifies the requested candidate and its
directory identities and bytes, and requires a currently unset selection.
It writes nothing. Its result includes the installation view, `candidate`,
`scope: "ordinaryLocalZipInitialSelectionV1"`, `confirmationSha256`,
`requiresConfirmation: true`, `selectionState: "unset"`,
`assessment: "initialSelectionAvailable"`, and `readOnly: true`.

After reviewing this result, pass its 64-hex-digit `confirmationSha256`
with the same explicit installation and candidate. GMM reconstructs the
review from current filesystem evidence, including the native receipt
identity and bytes. The digest binds approval to the exact state. The
shared receipt-bound selection writer independently verifies the receipt,
candidate and current selection, creates the selection record exclusively,
and reads it back. The success response includes the verified installation
view with `selected` equal to the exact candidate, `selectionState: "recorded"`,
`assessment: "selectionVerified"`, and `readOnly: false`. Both commands
return `payloadVerified: false`. They never execute the EXE.

An existing sole preselection or recorded choice refuses a new review or
confirmation, including an exact repeat after a completed choice. Another
concurrent request for the same candidate may return verified equivalence.
A different choice cannot replace the first. A lost response may leave a
valid selection or incomplete evidence. Preserve the record and use
`zip-show` to check the exact child. If creation never began, the same exact
review may still match; if a record exists, it must be verified or refused.
This guarantee relies on retained filesystem evidence and does not recover
history removed outside GMM. There is no clearing or switching command.

In addition to the receipt failures above, selection commands can return:

| Kind | Caller action |
| --- | --- |
| `zipPlanChanged` | Review the exact current receipt and candidate again. |
| `zipSelectionOccupied` | Inspect the already verified choice with `zip-show`. |
| `zipSelectionUncertain` | Preserve all evidence and inspect with `zip-show` before reviewing again. |

## Profile operations

All seven profile state-changing commands accept `--dry-run`. The result describes the
requested action, destination, relevant identifiers, confirmation requirement,
and current attention report. It performs no download, extraction, copy,
Junction change, launch, migration, or recovery. A fresh dry run creates no
database or Library; taking the required lock can create the data directory
and its empty `instance.lock`. Source import previews cannot know the upstream
archive contents or metadata until the real download.

`enable`, `disable`, and `set-variant` require `--confirm` for a real operation.
They are the explicit Game-directory write class: enable creates a Junction,
disable removes one, and Variant selection can retarget an enabled Junction.
The Variant command uses this gate even when the Mod is currently disabled,
so its confirmation rule does not depend on mutable enabled state.

Before a real state-changing operation, an unsafe status refuses the command.
Inspect `status` and resolve the issue in the window first. After explicit
user agreement, `--allow-attention` bypasses this aggregate refusal; it does
not bypass any Core ownership, recovery, or Game Session guard. An unreadable
sub-report remains an error when the aggregate guard is used.

Status includes pending staged Library imports and adoptions in
`stagedLibraryOperations`, naming the witness ID, Game, operation, staged path,
and any recovery error. These witnesses make `safeToProceed` false even when
their owned partial directory is hidden from the unreferenced-directory audit.

Inspection never runs startup recovery or migrations. Existing databases open
read-only, and a stale, failed, or unrecognised migration record is refused;
open the app to migrate it before inspecting. Real writes use a distinct
non-recovering Core constructor that migrates before operating. This preserves
pending witnesses for `status` instead of silently repairing them on open.

`launch` shares the app's reservation, injection, Loader ownership and exit
watcher. The CLI stays running and holds its instance lock for the entire Game
Session, then prints the final JSON result after the Game exits. Keep the
invocation alive while playing. Native injection requires Windows and the
existing Loader resolution rules (`GMM_LOADER_DLL`, beside the executable,
or the vendored development copy).

Headless launch supplies no session-event adapter and instantiates no Tauri
runtime. The Windows CI loader diagnostic rejects GUI system imports in both
debug and release CLI executables, so the CLI no longer needs the app's
Common-Controls v6 manifest. The window app still embeds its own manifest.

The CLI releases its own launch reservation on an ordinary launch failure and
clears its active Game Session when the exit watcher observes the Game ending.
Ctrl+C or force-killing the CLI can prevent that cleanup. It does not prove the
Game exited: dropping a child-process handle does not terminate the Game. The
CLI uses dead-PID recovery rather than a signal handler: before a real
state-changing command, it checks the recorded Game PID and clears the session
only if that process has exited, using the same liveness check as the window.
This also handles an interrupted caller whose Game exits later. Close the Game,
then retry `launch`, `enable`, or `disable`; no window is needed for a dead
active session. A live or inaccessible process remains a blocker, and the
refusal tells you to close the Game and retry. `--allow-attention` cannot bypass
that guard.

`status` adds `activeSessionLiveness`: `null` with no active session, or an
object with `state` (`live` or `stale`) and `remedy`. An inaccessible PID is
conservatively reported as live. The persisted `activeSession` and aggregate
`safeToProceed` retain their existing meaning: a stale record still makes the
aggregate false until a real write clears it. Status and dry runs read liveness
without deleting records or repairing Library witnesses.

Real writes also prune abandoned launch reservations when recorded process
identities prove them finished. If a crash happened before the child PID was
recorded, recovery cannot prove whether a Game was spawned; open the window and
use its explicit retirement action after confirming the Game is closed.

Example workflow:

```sh
gmm-cli status
gmm-cli import --game gimi --source 123456 --dry-run
gmm-cli import --game gimi --source 123456
gmm-cli mods --game gimi
gmm-cli enable --mod-id MOD_ID --dry-run
gmm-cli enable --mod-id MOD_ID --confirm
gmm-cli conflicts --game gimi
gmm-cli launch --game gimi
```
