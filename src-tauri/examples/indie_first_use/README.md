# First use of a ZIP game: isolated Windows experiment

Windows only, on local NTFS. On other systems the tool refuses and does
nothing. It has been tested with generated files only. Do not point it at real
games or saves yet. It is separate from GMM's app, CLI, database and library,
and is not part of any installer or release.

Each step is its own command. All paths must be full and exactly spelled.

```powershell
cd src-tauri
cargo build --locked --example indie_first_use
$tool = "target\debug\examples\indie_first_use.exe"
& $tool inspect C:\scratch\generated.zip          # prints the ZIP's SHA-256 and files
& $tool init C:\scratch\state                     # must not exist yet
& $tool import C:\scratch\state C:\scratch\generated.zip SHA256
& $tool prepare-folder C:\scratch\state C:\scratch\save\slot.dat # prints backup ID
& $tool open-folder C:\scratch\state --backup BACKUP_ID           # separate explicit action
# If there is no save yet, explicitly choose this instead of prepare-folder:
& $tool open-folder C:\scratch\state --no-save-yet
& $tool launch C:\scratch\state bin/program.exe   # always refused, see below
& $tool backup C:\scratch\state C:\scratch\save\slot.dat main
& $tool list C:\scratch\state                     # verifies every backup
& $tool copy-backup C:\scratch\state BACKUP_ID    # prints a separate verified save copy
```

| Command | Reads | Writes |
|---|---|---|
| `inspect` | the ZIP | nothing |
| `init` | the parent directory | a new private state directory |
| `import` | the ZIP | `game` in the state directory |
| `prepare-folder` | imported game and selected save file | a private save-required marker, then a new `save-folder-ID` |
| `open-folder --backup ID` | imported game, selected backup and its live source | nothing in managed state; asks Explorer to open the verified content directory |
| `open-folder --no-save-yet` | imported game | nothing in managed state; asks Explorer to open the verified content directory |
| `launch` | `game` | nothing |
| `backup` | the save file | a new `save-LABEL-ID` in the state directory |
| `list` | all backups | nothing |
| `copy-backup` | one verified backup by ID | a new `copy-save-LABEL-ID` in the state directory |

## What is enforced

- **Inputs are only read.** While in use, nobody else can write, rename or
  delete them. A file that a program has open for writing is refused.
- **One spelling.** Links, junctions, hard links, short names, other letter
  case, streams, relative paths and network paths are refused.
- **The ZIP must be unambiguous.** `archive.rs` refuses traversal, links,
  duplicate names, device names, non-ASCII names, comments, encryption, ZIP64,
  hidden data and headers that disagree. Some valid ZIPs are refused too.
  GMM's own planner and extractor then run on a private copy, and the result
  must match the plan.
- **Limits apply before anything is written**, and again whenever imported
  files are read back: 256 entries, 240 bytes and 16 levels in one path, 1,024
  files and directories including implied ones, 64 KiB of paths together, and
  64 MiB each for the ZIP and for all extracted files together.
- **Import takes the digest that `inspect` printed**, and starts nothing.
- **Imports and backups are staged.** A finished stage is verified and renamed to its final
  name without ever replacing anything. A failed or interrupted run leaves a
  `stage-` directory and changes nothing else. Run the command again. Nothing
  is deleted; old stages remain available for inspection.
- **The state directory is private.** Owner and access list are set when it is
  created and checked by every command. A backup's two directories, receipt
  and save file, and the equivalent objects in a save copy, must also have
  the current user as owner and a single full-access grant to that user.
  New backups and copies set this policy at creation.
  Existing backups with the same inherited owner-only grant remain valid.
  A different or unreadable permission policy causes refusal without repair.
- **Every use re-verifies** the recorded file identities and SHA-256 digests.

## First-version folder handoff

After inspection and explicit import, `prepare-folder` rechecks the imported
files and creates a new owner-only backup of the one save file you select.
Keep the printed backup ID. In a separate explicit `open-folder --backup`
command, the tool rechecks that backup's permissions, identity and bytes,
checks that the live save still matches it, and re-verifies the imported game.
If any of these checks fail, Explorer is not called. Select and back up the
save again if it changes. Saves inside the imported tree or elsewhere in
managed state, directories of saves, missing, empty, or unreadable saves are
refused. There is no save auto-discovery.

If you have no save yet, the separate `--no-save-yet` choice explicitly
means **no save protection** for this handoff. A bare `open-folder` is refused.
Once `prepare-folder` reaches the save selection, it creates a private,
non-replacing marker in state even if the selected file cannot be backed up.
This permanently disables `--no-save-yet` for that state. Retry preparation
with the correct save or use a fresh state for a new import. The existing
backup ID selects the save that must be protected at handoff.

The Explorer adapter uses the native folder `explore` verb on the exact held
`game\content` directory, with the folder class and no parameters. It refuses
paths longer than its ordinary Windows path limit. The hosted test substitutes
a recording opener and checks the exact directory; actual Explorer behavior
has not been exercised. GMM does not run any imported file through this action.
The checks and read handles live through the handoff call. Explorer is outside
GMM's control after the call returns. The game may change, and a user who runs
it manually gives it their own account's permissions. GMM does not track that
session. A changed import will require a fresh state and import to hand off
again; keep the original ZIP and earlier state for inspection.

## Launch is refused

`State::start` runs a program only if its caller vouches for the exact set of
imported files, by path and SHA-256. The tool has no such set, so `launch`
always refuses. Only the test supplies one, for the inert `indie_cli` fixture.
It is then created suspended in a kill-on-close job with an empty environment
and three inherited handles, and resumed only if its running image is the held
file. While it runs, every other command on that state directory is refused.

This does not make unknown programs safe: a started program has all the rights
of the user. Before launch can be enabled, someone must decide which programs
to trust and how that is recorded, and whether they need to be sandboxed.

## Make a save copy

`copy-backup` selects an existing `save-LABEL-ID` printed by `list`. It reads
only that verified backup, even when the live save is missing or edited. It
prints the relative path and SHA-256 of a new private copy with the original
filename and independent file identity. The receipt retains the original
backup's historical source information. The fixed `copy-` destination is
separate from the backup list. A second copy of the same backup refuses if
that destination exists; an interrupted attempt before publication can be
retried using a fresh stage. No old stages or copies are removed.

## Not covered

Restoring a live save is refused on Windows. The original save is never
changed by this tool. Also not covered: saves
made of several files, other processes of the same user, administrators, power
loss, and files that a virus scanner blocks for more than two seconds.

`GMM_FIRST_USE_TEST_INTERRUPT_BEFORE_PUBLISH` ends the process between staging
and publishing. It exists for the test.
