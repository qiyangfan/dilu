use super::*;

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn partial_append_failure_poison_store_reads_and_future_appends() -> Result<(), Box<dyn Error>> {
    let temporary = TempSession::new()?;
    let mut store = SessionStore::open(&temporary.file)?;
    let result = {
        let mut writer = FailAfterPrefix {
            file: &mut store.file,
            writes: 0,
        };
        persist_append(
            &mut store.poisoned,
            &mut writer,
            b"partial-record\n",
            |_| Ok(()),
        )
    };

    assert!(matches!(result, Err(SessionError::Io(_))));
    assert!(matches!(store.read_all(), Err(SessionError::StorePoisoned)));
    assert!(matches!(
        store.read_path("root"),
        Err(SessionError::StorePoisoned)
    ));
    assert!(matches!(
        store.append(SessionRecord::new(
            "root".to_owned(),
            None,
            "message".to_owned(),
            serde_json::json!({}),
        )),
        Err(SessionError::StorePoisoned)
    ));
    let partial_bytes = fs::read(&temporary.file)?;
    assert_eq!(partial_bytes, b"pa");
    drop(store);

    let reopened = SessionStore::open(&temporary.file);
    assert!(matches!(
        reopened,
        Err(SessionError::InvalidRecord { line: 1 })
    ));
    assert_eq!(fs::read(&temporary.file)?, partial_bytes);
    Ok(())
}

#[test]
fn sync_failure_poison_store_and_reopen_complete_record() -> Result<(), Box<dyn Error>> {
    let temporary = TempSession::new()?;
    let mut store = SessionStore::open(&temporary.file)?;
    let record = SessionRecord::new(
        "root".to_owned(),
        None,
        "message".to_owned(),
        serde_json::json!({"text":"root"}),
    );
    let mut line = serde_json::to_vec(&record)?;
    line.push(b'\n');
    let result = persist_append(&mut store.poisoned, &mut store.file, &line, |_| {
        Err(io::Error::other("injected sync failure"))
    });

    assert!(matches!(result, Err(SessionError::Io(_))));
    assert!(matches!(store.read_all(), Err(SessionError::StorePoisoned)));
    let persisted_bytes = fs::read(&temporary.file)?;
    assert_eq!(persisted_bytes, line);
    drop(store);

    let reopened = SessionStore::open(&temporary.file)?;
    assert_eq!(reopened.read_all()?, &[record]);
    assert_eq!(fs::read(&temporary.file)?, persisted_bytes);
    Ok(())
}

struct FailAfterPrefix<'a> {
    file: &'a mut File,
    writes: usize,
}

impl Write for FailAfterPrefix<'_> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.writes += 1;
        if self.writes == 1 {
            let count = buffer.len().min(2);
            self.file.write_all(&buffer[..count])?;
            Ok(count)
        } else {
            Err(io::Error::other("injected partial write failure"))
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

struct TempSession {
    directory: PathBuf,
    file: PathBuf,
}

impl TempSession {
    fn new() -> io::Result<Self> {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let directory =
            std::env::temp_dir().join(format!("dilu-session-unit-{}-{id}", std::process::id()));
        fs::create_dir(&directory)?;
        Ok(Self {
            file: directory.join("session.jsonl"),
            directory,
        })
    }
}

impl Drop for TempSession {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}
