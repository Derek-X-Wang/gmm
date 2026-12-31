# First use of a ZIP game: isolated Windows experiment

Windows only, on local NTFS. On other systems the tool refuses and does
nothing. It has been tested with generated files only. Do not point it at real
games or saves yet. It is separate from GMM's app, CLI, database and library,
and is not part of any installer or release.

Each step is its own command. All paths must be full and exactly spelled.

The private `generated-changed-save-review` acceptance route is for generated
paired installations only. It uses the shared native GMM readers. Supply the
incoming save ZIP, its reviewed SHA-256, the paired installation child and its
literal relative save placement. The default decision preserves everything and
skips further review. Only after a stale or unreadable receipt refusal, an
explicit `--review-older OLDER_ZIP OLDER_SHA256 ORIGINAL_ZIP ORIGINAL_SHA256
NEW_CHILD RELATIVE` choice can request a fresh read-only reinstall preview.
Both selected ZIPs must be in the exact installation parent or one of its
ancestors. The older ZIP must be separately chosen, and the new child must be
a separately named sibling. A successful preview reports matching evidence of
absence at inspection and placement; it carries no confirmation token or
restore authority. The example does not create a new installation through this
route. Current save location and compatibility remain unknown.

```powershell
cd src-tauri
cargo build --locked --example indie_first_use
$tool = "target\debug\examples\indie_first_use.exe"
& $tool inspect C:\scratch\generated.zip          # prints the ZIP's SHA-256 and files
& $tool init C:\scratch\state                     # must not exist yet
& $tool import C:\scratch\state C:\scratch\generated.zip SHA256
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
| `launch` | `game` | nothing |
| `backup` | the save file | a new `save-LABEL-ID` in the state directory |
| `list` | all backups | nothing |
| `copy-backup` | one verified backup by ID | a new `copy-save-LABEL-ID` in the state directory |

## What is enforced

- **Inputs are only read.** While in use, nobody else can write, rename or
  delete them. A file that a program has open for writing is refused.
- **One spelling.** Links, junctions, hard links, short names, other letter
  case, streams, relative paths and network paths are refused.
- **The ZIP must be unambiguous.** `src/zip_game_install/archive.rs` refuses traversal, links,
  duplicate names, device names, non-ASCII names, comments, encryption, ZIP64,
  hidden data and headers that disagree. Some valid ZIPs are refused too.
  GMM's own planner and extractor then run on a private copy, and the result
  must match the plan.
- **Limits apply before anything is written**, and again whenever imported
  files are read back: 256 entries, 240 bytes and 16 levels in one path, 1,024
  files and directories including implied ones, 64 KiB of paths together, and
  64 MiB each for the ZIP and for all extracted files together.
- **Import takes the digest that `inspect` printed**, and starts nothing.
- **Writes are staged.** A finished stage is verified and renamed to its final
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

## Separate local ZIP installation and Play candidate

The new source experiment has its own installation and selection receipts.
Use `inspect ZIP` to obtain the digest, then `zip-install ZIP SHA256 PARENT`
with an existing, explicitly chosen local NTFS parent. It returns the full
path of a new private `zip-install-…` child. The installed game files are in
that child's `content` directory. The original ZIP stays where it was. An
interrupted installation leaves a private stage that cannot be used for Play.

`zip-candidates CHILD` displays the exact installed `.exe` paths relative to
`content`. One candidate is preselected; with several, `zip-select CHILD
EXACT_PATH` records the deliberate choice once. With none, Play refuses.
`zip-play CHILD` is a separate action that checks only the selected EXE, its
ancestor directories and installation ownership. It always refuses actual
execution in this experimental command build. Only the integration test can
exercise the known inert generated fixture using an owned process handle.
There is no save, backup or full-installed-tree prerequisite for this action.
A later fresh install gets a fresh child and selection. Changing an already
recorded selection is deferred.

## Full GMM archive experiment

`archive-inspect ARCHIVE` verifies the version-1 package and prints its digest,
relative entries, and declared save mode. Confirm that digest explicitly with
`archive-reinstall ARCHIVE SHA256 NEW_CHILD`, where `NEW_CHILD` is an absent
full path below an existing local NTFS directory, named `zip-install-<ULID>`
with a fresh canonical ULID. The digest is checked against the held input bytes.
Only a full game archive with an in-game save or an explicit no-save declaration
is supported. Separate saves and save-only archives are refused before staging.

The full package uses its verified inventory directly. Every entry under `game/`
is created under `content/`, including empty directories and files and names
that the ordinary ZIP importer would filter. A private copy of the package and
a receipt naming the package's source identity, digest and declared save mode
accompany the new installation. Old installations and the original archive are
preserved. An occupied destination is refused. If readback fails after
publication, the new child remains for inspection and the command reports
failure. Listing and selection use the same fresh installation receipt as
`zip-install`; the experimental Play command still always refuses execution.
The ordinary ZIP commands reserve `manifest.json` with an explicit `game/` or
`save/` root for the archive reader.

## Original game ZIP with an optional save-only package

Use this separate experiment when the original game ZIP and a version-1 GMM
save-only ZIP are available. Every plan requires an explicit choice:

- `--save ARCHIVE RELATIVE` means the caller identifies the save package as
  appropriate for this game and names a directory relative to the new
  installation's `content`. Use plain safe slash-separated components.
- `--history ARCHIVE OLD_CHILD` checks a previous completed import's private
  installation receipt, ownership, and private copies of both ZIPs. Both
  selected archives must match the exact recorded digests and copied bytes.
  It proposes that receipt's recorded in-game destination without reading
  or copying the previous live save. A plain installation, full archive,
  skipped import, interrupted stage or mismatched history cannot supply it.
- `--without-save` installs the original game ZIP alone. Any save files
  already supplied by the original ZIP remain exactly as supplied.

Run `zip-reinstall-plan GAME NEW_CHILD CHOICE` first. It lists the game digest,
save digest and selected destination (or explicit skip), the resulting relative
inventory and the confirmation SHA-256. `NEW_CHILD` follows the same exact
absent NTFS `zip-install-<ULID>` naming contract as full archive reinstall.
Confirm the displayed plan with
`zip-reinstall GAME NEW_CHILD CONFIRMATION CHOICE`, repeating the same choice.
The command rebuilds the plan and compares the confirmation before staging.
A changed input, target, relative destination or history requires a fresh
plan. A filename or the contents of a save cannot identify its game.

This route preserves the literal relative game ZIP inventory, including an
outer directory, empty directories, and normally filtered files. The proposed
save directory must be entirely absent from that inventory, including case
aliases and implicit directories. Existing exact ancestor directories are
allowed, but files and conflicting spellings are refused. The caller can
explicitly choose the without-save plan after a conflict.

Game and vetted save entries are staged in the same private installation,
checked by exact inventory and byte readback, then published by the existing
identity-checked no-replace rename. Private copies of the selected ZIPs and
the receipt preserve their provenance. Installed save files are excluded from
EXE selection; the experimental Play command still refuses execution.
A failed or interrupted attempt retains its stage for inspection. The source
ZIPs and previous installations remain untouched. External restoration,
collision replacement, and persistent choice defaults are deferred.

## Prepare an uninstall archive (source-only experiment)

`zip-prepare-uninstall-archive CHILD MODE NAME CHOICE` has two explicit modes,
`game-and-save` and `save-only`. `NAME` is a new simple `.zip` filename under
the installation's private `archives` directory. Confirm `--no-save` for a
full archive, or `--save content/RELATIVE` for an exact in-game directory.
The supported generated outside-game case is an existing private `external`
subtree beside `content` in the owned installation: confirm `--save external`
or `--save external/RELATIVE`. Arbitrary external paths and older installs
without the reserved private archive directory are unsupported.

The ordinary command refuses before any mutation. `zip-install-v1.json`
identifies an owned installation but supplies no running-session witness.
The older `State` experiment's `running.lock` and GMM's data-directory lock
belong to different ownership and launch paths. A future compatible session
provider must fence cooperating writers and report current idle generation
through the entire operation. Normal command arguments and environment cannot
provide this authority. The generated integration test supplies a held,
test-only mutex gate in an installation it creates using ordinary `zip-install`;
there is no actual session or launched game in that test.

The shared command implementation checks the installed receipt, root/content
identities, digest of the held private original ZIP, and confirmed save scope.
The writer maps the actual `content` directory to portable `game/`; the guard
validates the same mode, selected directory identity, inventory and bytes,
including a separate `save/` root where appropriate. The existing extractor's
children are read-only through exact anchored no-reparse, single-link handles;
the owned content root, outside selection, archive directory and archive files
retain the explicit private policy. The guard keeps the final archive open
against writes and replacement through durable recording and readback, and
rechecks current authority and archive bytes afterwards. Held directory handles
and repeated enumeration do not prevent arbitrary external processes from
creating children or otherwise changing state. Only a truthful cooperating
session fence can establish that scope of quiescence.

A create-only private `prepare-<ULID>.json` receipt records the operation,
installation receipt identity/digest, owned root and content identities,
original copy fingerprint, archive filename/identity/SHA-256, mode and
confirmed save scope with its directory identity. The portable archive carries
no new absolute path. A persist or verification error reports incomplete and
preserves the produced file and any receipt bytes for inspection. The receipt
is a historical observation only. No removal authority or reusable token is
issued. All source files and external saves stay in place. There is no real
uninstall, Recycle Bin operation, save restoration, UI, or launch in this route.
