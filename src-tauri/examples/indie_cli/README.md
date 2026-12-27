# Synthetic indie CLI experiment

Linux only, with procfs, directory fsync, flock, filesystem birth times and
renameat2 exclusive publication and atomic exchange. Other platforms refuse
before accessing data, except for the two exact Windows invocations under
[Windows](#windows).

The experiment covers one generated ZIP, one explicitly selected fixture
and one explicitly selected generated external save directory per independent
data directory. A save is the regular, single-link file slot.dat, at most
64 KiB, with content edits allowed in place. Each backup ID can be restored
once, with idempotent retry of the same transaction. The tool refuses ownership
ambiguity and retains all stages, receipts, previous generations and swapped
files for inspection.

Build and invoke from src-tauri on a Linux development environment with the
repository's ordinary build prerequisites:

```sh
cargo build --locked --example indie_cli
cli="$PWD/target/debug/examples/indie_cli"
scratch=$(mktemp -d)
"$cli" --data-dir "$scratch/state" init
"$cli" --data-dir "$scratch/state" generate-zip "$scratch/generated.zip"
"$cli" --data-dir "$scratch/state" add "$scratch/generated.zip"
"$cli" --data-dir "$scratch/state" select fixture.json
"$cli" --data-dir "$scratch/state" launch fixture.json
"$cli" --data-dir "$scratch/state" generate-save "$scratch/save"
"$cli" --data-dir "$scratch/state" set-save-dir "$scratch/save"
generation=$("$cli" --data-dir "$scratch/state" backup slot.dat)
printf 'synthetic edited save\n' > "$scratch/save/slot.dat"
"$cli" --data-dir "$scratch/state" restore "$generation" --confirm
cmp "$scratch/save/slot.dat" "$scratch/state/$generation/slot.dat"
```

Each invocation opens the isolated state afresh. The source-built CLI contains
a fixed fixture mode which prints two messages and exits. The generated ZIP
contains a small descriptor with the SHA-256 of that build and a text marker.
It contains no executable. Add uses GMM's ZIP planner/extractor with a smaller
1 MiB / four-entry budget; the input ZIP itself is also bounded. The trusted
running image is hashed directly, with GMM's existing 2 GiB byte cap. Select
records the extracted descriptor identity and SHA-256. Launch rechecks the
descriptor and its embedded image digest against the running kernel-pinned
executable. Launch invokes only that running image in fixture mode, directly with a
cleared environment and fixed arguments. The instance lock plus an inherited
fixture flock fences commands until the child exits, including if its
launcher is killed.

The generated external directory is bound to its exact path, filesystem
identity and the state that generated it. A chain of terminal restore
receipts records the permitted slot inode changes. Backup publishes a
verified, uniquely named generation by exclusive rename. Restore verifies the
selected backup and keeps a separate verified pre-restore copy before
publishing its transaction witness. The staged replacement is exchanged
atomically with the slot. Both inodes remain on disk. A fresh explicitly
confirmed retry verifies the witness and both identities/digests to determine
whether the exchange has already occurred, then verifies the live bytes
before recording completion. Nothing is recursively removed.

If the live save is edited in place after such an interruption, the retry
refuses, because finishing it could not account for the edit. That edit then
exists only in the live file. An explicit command adds a separate copy:

```sh
"$cli" --data-dir "$scratch/state" preserve-edited-save "$generation"
```

It applies only when the exchange is witnessed, no completion receipt exists,
every recorded copy still matches and the live file is the restored one with
different content. It prints the copy's path within the state directory and
its SHA-256 only after repeating those checks, publishing by exclusive rename
and reading the copy back. Each request makes a new uniquely named copy. The
restore stays unfinished, and no command consumes the copy. A refusal of the
initial checks writes nothing. A later failure leaves a new unreported stage or
copy for inspection. An edit made before the exchange, or a replaced live file,
is refused.

Two commands together resolve that state without losing a version:

```sh
"$cli" --data-dir "$scratch/state" keep-live-save "$generation" --confirm
"$cli" --data-dir "$scratch/state" backup slot.dat
copy=$("$cli" --data-dir "$scratch/state" copy-backup "$generation")
"$cli" --data-dir "$scratch/state" restore "$copy" --confirm
```

`keep-live-save` applies under the same conditions as `preserve-edited-save`.
It closes the interrupted restore and is not a restore: it writes nothing in
the save directory and adds one receipt, kept-live.json, to the transaction.
No completion receipt is written. The receipt records the witnessed exchange as
a link in the permitted slot changes, so ordinary backup works again. The
closed attempt is terminal. Repeating the command only reports that, and
restoring that backup ID is refused from then on.

`copy-backup` keeps the original bytes restorable. It accepts only a backup
whose restore was closed this way, verifies the original again and publishes
the same bytes as a new, independent backup ID. It changes neither the original
nor the live save. Restoring the new ID is a separate, explicitly confirmed
ordinary restore, which retains the save it replaces. If the original no longer
verifies, the copy is refused. Each request makes another copy.

The test process may set GMM_INDIE_TEST_INTERRUPT_AFTER_EXCHANGE=1 on a
restore invocation to kill that experiment process immediately after the
exchange and directory sync, before the completion receipt. The tests
assert SIGKILL and retry in a fresh process. This models process interruption
on the same running system. There is no such switch inside keep-live-save or
copy-backup: their tests reconstruct the files that an interruption before or
after publication would leave, and do not kill a process there. Power loss,
disk failure and hardware write-cache durability have not been tested. Receipts are local integrity/ownership
records, with private directories and cooperative writers as the trust
boundary. A hostile process with the same UID, privileged mount changes,
and concurrent external game writes are outside this synthetic experiment;
descriptor-relative access and before/after identity checks preserve evidence
when a mismatch is observed. Do not point it at real games or saves.

Ordinary CI discovers the example and integration test automatically. For
focused local verification, build the example before running the named suite:

```sh
cargo build --locked -j 2 --example indie_cli
cargo clippy --locked -j 2 --example indie_cli --test indie_cli -- -D warnings
cargo test --locked -j 2 --test indie_cli -- --test-threads=2
```

## Windows

Only these two invocations do anything. Every other one, including every save,
backup and restore command, is refused before accessing data.

```text
indie_cli.exe --synthetic-fixture
indie_cli.exe --data-dir ABSENT_DIR launch fixture.json
```

The first is the inert fixture: two messages and exit, with no data access.

The second generates a fixture and launches it once. Unlike on Linux there is
no init, add or select, and an existing directory is never opened. ABSENT_DIR
must be a new directory with a plain ASCII name under an existing parent on a
fixed local drive, spelled exactly as Windows canonicalizes it. Links, short
names, other letter case, `\\?\` paths and network paths are refused.

The launcher opens its own running image so that it cannot be written, deleted
or renamed, and hashes it. It creates the directory, fixture.lock and the
fixture.json descriptor, then starts that same image with only
`--synthetic-fixture`. It confirms the child's image path, reports its PID and
creation time on stderr, and succeeds only if the child exits successfully.
The child inherits the exclusive fixture.lock handle, so the file stays
unopenable until the child exits, including if the launcher is killed. Nothing
is terminated or removed: the directory is kept, also after a failure.

Limits: the directory gets its parent's permissions, and whether other users
can write to it is not checked. A replacement of the example's file between
its start and its opening by the launcher is not detected. As on Linux,
hostile processes are out of scope.

The example is separate from GMM's desktop runtime, CLI, database, library,
and game sessions. No installer or release integration is involved.
