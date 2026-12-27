mod fs;
mod model;

use std::path::Path;
use std::time::Duration;

use model::Store;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["--synthetic-fixture"] {
        println!("synthetic fixture running");
        std::thread::sleep(Duration::from_secs(5));
        println!("synthetic fixture finished");
        return Ok(());
    }
    let [flag, data, command @ ..] = args.as_slice() else {
        return Err(usage());
    };
    if flag != "--data-dir" {
        return Err(usage());
    }
    let data = Path::new(data);
    if command == ["init"] {
        return Store::init(data);
    }
    let store = Store::open(data)?;
    match command {
        [cmd, path] if cmd == "generate-zip" => store.generate_zip(Path::new(path)),
        [cmd, path] if cmd == "generate-save" => store.generate_save(Path::new(path)),
        [cmd, path] if cmd == "add" => store.add(Path::new(path)),
        [cmd, fixture] if cmd == "select" && fixture == "fixture.json" => store.select(),
        [cmd, fixture] if cmd == "launch" && fixture == "fixture.json" => store.launch(),
        [cmd, path] if cmd == "set-save-dir" => store.set_save_dir(Path::new(path)),
        [cmd, file] if cmd == "backup" && file == "slot.dat" => store.backup(),
        [cmd, generation, confirm] if cmd == "restore" && confirm == "--confirm" => {
            store.restore(generation)
        }
        [cmd, generation] if cmd == "preserve-edited-save" => {
            store.preserve_edited_save(generation)
        }
        [cmd, generation, confirm] if cmd == "keep-live-save" && confirm == "--confirm" => {
            store.keep_live_save(generation)
        }
        // Say what would be given up before asking for the confirmation.
        [cmd, _] if cmd == "keep-live-save" => Err(
            "keep-live-save closes an interrupted restore without completing it; \
             that backup ID can then never be restored, only copied to a new one \
             with copy-backup; add --confirm to proceed"
                .into(),
        ),
        [cmd, generation] if cmd == "copy-backup" => store.copy_backup(generation),
        _ => Err(usage()),
    }
}

fn usage() -> Box<dyn std::error::Error> {
    "usage: --data-dir ABSENT_OR_OWNED_ABSOLUTE_DIR \
     init | generate-zip ABSOLUTE_PATH | generate-save ABSENT_ABSOLUTE_DIR | \
     add ABSOLUTE_ZIP | select fixture.json | launch fixture.json | \
     set-save-dir ABSOLUTE_DIR | backup slot.dat | restore BACKUP_ID --confirm | \
     preserve-edited-save BACKUP_ID | keep-live-save BACKUP_ID --confirm | \
     copy-backup BACKUP_ID"
        .into()
}
