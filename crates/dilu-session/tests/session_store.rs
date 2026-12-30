use std::error::Error;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use dilu_session::{CURRENT_FORMAT_VERSION, SessionError, SessionRecord, SessionStore};
use serde_json::json;

static NEXT_TEMP_ID: AtomicUsize = AtomicUsize::new(0);

struct TempSession {
    directory: PathBuf,
    file: PathBuf,
}

impl TempSession {
    fn new() -> io::Result<Self> {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let directory =
            std::env::temp_dir().join(format!("dilu-session-{}-{id}", std::process::id()));
        fs::create_dir(&directory)?;
        let file = directory.join("session.jsonl");
        Ok(Self { directory, file })
    }
}

impl Drop for TempSession {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

fn record(id: &str, parent_id: Option<&str>) -> SessionRecord {
    SessionRecord::new(
        id.to_owned(),
        parent_id.map(str::to_owned),
        "message".to_owned(),
        json!({"text": id}),
    )
}

#[test]
fn appends_records_without_changing_existing_bytes() -> Result<(), Box<dyn Error>> {
    let temporary = TempSession::new()?;
    let mut store = SessionStore::open(&temporary.file)?;
    store.append(record("root", None))?;
    let first_bytes = fs::read(&temporary.file)?;

    store.append(record("child", Some("root")))?;
    let all_bytes = fs::read(&temporary.file)?;

    assert!(all_bytes.starts_with(&first_bytes));
    assert_eq!(store.read_all()?.len(), 2);
    assert_eq!(CURRENT_FORMAT_VERSION, 2);
    Ok(())
}

#[test]
fn reopens_store_with_the_same_records_and_parent_path() -> Result<(), Box<dyn Error>> {
    let temporary = TempSession::new()?;
    {
        let mut store = SessionStore::open(&temporary.file)?;
        store.append(record("root", None))?;
        store.append(record("child", Some("root")))?;
    }

    let reopened = SessionStore::open(&temporary.file)?;
    let records = reopened.read_all()?;
    assert_eq!(
        records
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        ["root", "child"]
    );
    let path = reopened.read_path("child")?;
    assert_eq!(
        path.iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        ["root", "child"]
    );
    Ok(())
}

#[test]
fn rejects_missing_parent_and_duplicate_id_without_changing_file() -> Result<(), Box<dyn Error>> {
    let temporary = TempSession::new()?;
    let mut store = SessionStore::open(&temporary.file)?;
    store.append(record("root", None))?;
    let original = fs::read(&temporary.file)?;

    let missing_parent = store.append(record("orphan", Some("missing")));
    assert!(matches!(
        missing_parent,
        Err(SessionError::MissingParent(_))
    ));
    let duplicate_id = store.append(record("root", None));
    assert!(matches!(duplicate_id, Err(SessionError::DuplicateId(_))));
    assert_eq!(fs::read(&temporary.file)?, original);
    Ok(())
}

#[test]
fn rejects_a_second_root_without_changing_file() -> Result<(), Box<dyn Error>> {
    let temporary = TempSession::new()?;
    let mut store = SessionStore::open(&temporary.file)?;
    store.append(record("root", None))?;
    let original = fs::read(&temporary.file)?;

    let second_root = store.append(record("another-root", None));

    assert!(matches!(second_root, Err(SessionError::MultipleRoots)));
    assert_eq!(fs::read(&temporary.file)?, original);
    Ok(())
}

#[test]
fn reads_only_the_selected_branch_from_root_to_leaf() -> Result<(), Box<dyn Error>> {
    let temporary = TempSession::new()?;
    let mut store = SessionStore::open(&temporary.file)?;
    store.append(record("root", None))?;
    store.append(record("left", Some("root")))?;
    store.append(record("right", Some("root")))?;

    let path = store.read_path("left")?;

    assert_eq!(
        path.iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        ["root", "left"]
    );
    Ok(())
}

#[test]
fn rejects_unknown_format_version_without_changing_file() -> Result<(), Box<dyn Error>> {
    let temporary = TempSession::new()?;
    let bytes = b"{\"format_version\":99,\"id\":\"root\",\"parent_id\":null,\"kind\":\"message\",\"payload\":{}}\n";
    fs::write(&temporary.file, bytes)?;

    let result = SessionStore::open(&temporary.file);

    assert!(matches!(result, Err(SessionError::UnsupportedVersion(99))));
    assert_eq!(fs::read(&temporary.file)?, bytes);
    Ok(())
}

#[test]
fn rejects_malformed_record_without_changing_file() -> Result<(), Box<dyn Error>> {
    let temporary = TempSession::new()?;
    let bytes = b"{\"format_version\":1\n";
    fs::write(&temporary.file, bytes)?;

    let result = SessionStore::open(&temporary.file);

    assert!(matches!(
        result,
        Err(SessionError::InvalidRecord { line: 1 })
    ));
    assert_eq!(fs::read(&temporary.file)?, bytes);
    Ok(())
}

#[test]
fn migrates_version_one_records_and_keeps_existing_bytes() -> Result<(), Box<dyn Error>> {
    let temporary = TempSession::new()?;
    let legacy = b"{\"format_version\":1,\"id\":\"root\",\"parent_id\":null,\"kind\":\"message\",\"payload\":{\"text\":\"old\"}}\n";
    fs::write(&temporary.file, legacy)?;

    let mut store = SessionStore::open(&temporary.file)?;
    let records = store.read_all()?;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].format_version, CURRENT_FORMAT_VERSION);
    assert_eq!(records[0].payload["text"], "old");
    assert!(fs::read(&temporary.file)?.starts_with(legacy));

    store.append(record("child", Some("root")))?;
    let bytes = fs::read(&temporary.file)?;
    assert!(bytes.starts_with(legacy));
    assert_eq!(store.read_all()?.len(), 2);
    Ok(())
}

#[test]
fn roundtrips_image_attachments_in_version_two_records() -> Result<(), Box<dyn Error>> {
    let temporary = TempSession::new()?;
    let mut store = SessionStore::open(&temporary.file)?;
    let payload = json!({
        "text": "see image",
        "attachments": [{
            "media_type": "image/png",
            "name": "shot.png",
            "data": "iVBORw0KGgo="
        }]
    });
    let entry = SessionRecord::new("root".to_owned(), None, "message".to_owned(), payload);
    store.append(entry)?;

    let reopened = SessionStore::open(&temporary.file)?;
    let records = reopened.read_all()?;
    assert_eq!(
        records[0].payload["attachments"][0]["media_type"],
        "image/png"
    );
    assert_eq!(records[0].payload["attachments"][0]["data"], "iVBORw0KGgo=");
    Ok(())
}

#[test]
fn rejects_malformed_or_mismatched_attachments_in_version_two_records() -> Result<(), Box<dyn Error>>
{
    for attachment in [
        json!({"media_type": "image/png", "data": "not base64"}),
        json!({"media_type": "image/jpeg", "data": "iVBORw0KGgo="}),
        json!({"media_type": "image/svg+xml", "data": "iVBORw0KGgo="}),
        json!({"media_type": "image/png", "name": 7, "data": "iVBORw0KGgo="}),
    ] {
        let temporary = TempSession::new()?;
        let payload = json!({"text": "x", "attachments": [attachment]});
        let entry = SessionRecord::new("root".to_owned(), None, "message".to_owned(), payload);
        let mut store = SessionStore::open(&temporary.file)?;
        let result = store.append(entry);
        assert!(matches!(
            result,
            Err(SessionError::InvalidRecord { line: 0 })
        ));
    }
    Ok(())
}
