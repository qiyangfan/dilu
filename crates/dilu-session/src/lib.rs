use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CURRENT_FORMAT_VERSION: u32 = 2;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub format_version: u32,
    pub id: String,
    pub parent_id: Option<String>,
    pub kind: String,
    pub payload: Value,
}

impl SessionRecord {
    pub fn new(id: String, parent_id: Option<String>, kind: String, payload: Value) -> Self {
        Self {
            format_version: CURRENT_FORMAT_VERSION,
            id,
            parent_id,
            kind,
            payload,
        }
    }
}

#[derive(Debug)]
pub enum SessionError {
    Io(io::Error),
    Serialization(serde_json::Error),
    InvalidRecord { line: usize },
    UnsupportedVersion(u32),
    DuplicateId(String),
    MissingParent(String),
    MultipleRoots,
    EmptyField(&'static str),
    RecordNotFound(String),
    ParentCycle(String),
    StorePoisoned,
}

impl fmt::Display for SessionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "session storage I/O failed: {error}"),
            Self::Serialization(error) => {
                write!(formatter, "session record encoding failed: {error}")
            }
            Self::InvalidRecord { line } => {
                write!(formatter, "invalid session record at line {line}")
            }
            Self::UnsupportedVersion(version) => {
                write!(formatter, "unsupported session format version {version}")
            }
            Self::DuplicateId(id) => write!(formatter, "duplicate session record id: {id}"),
            Self::MissingParent(id) => write!(formatter, "session parent does not exist: {id}"),
            Self::MultipleRoots => formatter.write_str("session already has a root record"),
            Self::EmptyField(field) => write!(formatter, "session record field is empty: {field}"),
            Self::RecordNotFound(id) => write!(formatter, "session record does not exist: {id}"),
            Self::ParentCycle(id) => write!(formatter, "session parent cycle at record: {id}"),
            Self::StorePoisoned => formatter.write_str(
                "session store cannot serve data after an I/O failure; reopen it to recover",
            ),
        }
    }
}

impl Error for SessionError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Serialization(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for SessionError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub struct SessionStore {
    file: File,
    file_path: PathBuf,
    records: Vec<SessionRecord>,
    indices: HashMap<String, usize>,
    poisoned: bool,
}

impl SessionStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SessionError> {
        let file_path = path.as_ref().to_path_buf();
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .read(true)
            .open(&file_path)?;
        let mut reader = file.try_clone()?;
        let mut contents = Vec::new();
        reader.read_to_end(&mut contents)?;

        let mut store = Self {
            file,
            file_path,
            records: Vec::new(),
            indices: HashMap::new(),
            poisoned: false,
        };
        store.load(&contents)?;
        Ok(store)
    }

    /// 会话文件路径（派生文件如导出文本写在其旁；只读访问不触碰会话字节）。
    pub fn path(&self) -> &Path {
        &self.file_path
    }

    pub fn append(&mut self, record: SessionRecord) -> Result<(), SessionError> {
        if self.poisoned {
            return Err(SessionError::StorePoisoned);
        }
        self.validate_new_record(&record)?;
        let mut line = serde_json::to_vec(&record).map_err(SessionError::Serialization)?;
        line.push(b'\n');

        persist_append(&mut self.poisoned, &mut self.file, &line, |file| {
            file.sync_data()
        })?;
        self.index_record(record);
        Ok(())
    }

    pub fn read_all(&self) -> Result<&[SessionRecord], SessionError> {
        if self.poisoned {
            return Err(SessionError::StorePoisoned);
        }
        Ok(&self.records)
    }

    pub fn read_path(&self, id: &str) -> Result<Vec<SessionRecord>, SessionError> {
        if self.poisoned {
            return Err(SessionError::StorePoisoned);
        }
        let mut path = Vec::new();
        let mut visited = HashSet::new();
        let mut current_id = id;

        loop {
            if !visited.insert(current_id.to_owned()) {
                return Err(SessionError::ParentCycle(current_id.to_owned()));
            }
            let index = self
                .indices
                .get(current_id)
                .copied()
                .ok_or_else(|| SessionError::RecordNotFound(current_id.to_owned()))?;
            let record = &self.records[index];
            path.push(record.clone());
            match record.parent_id.as_deref() {
                Some(parent_id) => current_id = parent_id,
                None => break,
            }
        }

        path.reverse();
        Ok(path)
    }

    fn load(&mut self, contents: &[u8]) -> Result<(), SessionError> {
        if contents.is_empty() {
            return Ok(());
        }
        for (index, line) in contents.split_inclusive(|byte| *byte == b'\n').enumerate() {
            if !line.ends_with(b"\n") {
                return Err(SessionError::InvalidRecord { line: index + 1 });
            }
            let record = decode_record(&line[..line.len() - 1], index + 1)?;
            self.validate_new_record(&record)
                .map_err(|_| SessionError::InvalidRecord { line: index + 1 })?;
            self.index_record(record);
        }
        Ok(())
    }

    fn validate_new_record(&self, record: &SessionRecord) -> Result<(), SessionError> {
        if record.format_version != CURRENT_FORMAT_VERSION {
            return Err(SessionError::UnsupportedVersion(record.format_version));
        }
        validate_record_payload(record).map_err(|_| SessionError::InvalidRecord { line: 0 })?;
        if record.id.is_empty() {
            return Err(SessionError::EmptyField("id"));
        }
        if record.kind.is_empty() {
            return Err(SessionError::EmptyField("kind"));
        }
        if self.indices.contains_key(&record.id) {
            return Err(SessionError::DuplicateId(record.id.clone()));
        }
        if record.parent_id.is_none() && !self.records.is_empty() {
            return Err(SessionError::MultipleRoots);
        }
        if let Some(parent_id) = &record.parent_id
            && !self.indices.contains_key(parent_id)
        {
            return Err(SessionError::MissingParent(parent_id.clone()));
        }
        Ok(())
    }

    fn index_record(&mut self, record: SessionRecord) {
        let index = self.records.len();
        self.indices.insert(record.id.clone(), index);
        self.records.push(record);
    }
}

fn persist_append<W, Sync>(
    poisoned: &mut bool,
    writer: &mut W,
    bytes: &[u8],
    sync: Sync,
) -> Result<(), SessionError>
where
    W: Write + ?Sized,
    Sync: FnOnce(&mut W) -> io::Result<()>,
{
    if *poisoned {
        return Err(SessionError::StorePoisoned);
    }
    if let Err(error) = writer.write_all(bytes).and_then(|()| sync(writer)) {
        *poisoned = true;
        return Err(SessionError::Io(error));
    }
    Ok(())
}

fn decode_record(line: &[u8], line_number: usize) -> Result<SessionRecord, SessionError> {
    let value: Value = serde_json::from_slice(line)
        .map_err(|_| SessionError::InvalidRecord { line: line_number })?;
    let version = value
        .get("format_version")
        .and_then(Value::as_u64)
        .and_then(|version| u32::try_from(version).ok())
        .ok_or(SessionError::InvalidRecord { line: line_number })?;
    match version {
        // 版本化迁移链接缝（宪法 Article 4）：新增版本 = 新解码分支 + 保留
        // 全部旧分支永不删（旧格式永远能读，写只写最新格式）。
        1 => decode_record_v1(value, line_number).map(migrate_record_v1_to_v2),
        2 => decode_record_v2(value, line_number),
        other => Err(SessionError::UnsupportedVersion(other)),
    }
}

/// v1 记录解码（迁移链接缝的具名分支）：后续版本各自成函数，旧分支原样保留。
fn decode_record_v1(value: Value, line_number: usize) -> Result<SessionRecord, SessionError> {
    serde_json::from_value(value).map_err(|_| SessionError::InvalidRecord { line: line_number })
}

fn migrate_record_v1_to_v2(mut record: SessionRecord) -> SessionRecord {
    record.format_version = CURRENT_FORMAT_VERSION;
    record
}

fn decode_record_v2(value: Value, line_number: usize) -> Result<SessionRecord, SessionError> {
    let record: SessionRecord = serde_json::from_value(value)
        .map_err(|_| SessionError::InvalidRecord { line: line_number })?;
    validate_record_payload(&record)
        .map_err(|_| SessionError::InvalidRecord { line: line_number })?;
    Ok(record)
}

fn validate_record_payload(record: &SessionRecord) -> Result<(), ()> {
    let Some(attachments) = record.payload.get("attachments") else {
        return Ok(());
    };
    if attachments.is_null() {
        return Ok(());
    }
    let Some(attachments) = attachments.as_array() else {
        return Err(());
    };
    if attachments.len() > 10 {
        return Err(());
    }
    let mut total = 0usize;
    for item in attachments {
        let media_type = item.get("media_type").and_then(Value::as_str).ok_or(())?;
        if !matches!(
            media_type,
            "image/png" | "image/jpeg" | "image/webp" | "image/gif"
        ) {
            return Err(());
        }
        match item.get("name") {
            None | Some(Value::Null) => {}
            Some(value) => {
                value.as_str().ok_or(())?;
            }
        }
        let data = item.get("data").and_then(Value::as_str).ok_or(())?;
        let bytes = decode_base64(data)?;
        if bytes.is_empty() || bytes.len() > 5 * 1024 * 1024 {
            return Err(());
        }
        total = total.checked_add(bytes.len()).ok_or(())?;
        if total > 20 * 1024 * 1024 {
            return Err(());
        }
        let detected = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some("image/png")
        } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
            Some("image/jpeg")
        } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            Some("image/gif")
        } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            Some("image/webp")
        } else {
            None
        };
        if detected != Some(media_type) {
            return Err(());
        }
    }
    Ok(())
}

fn decode_base64(text: &str) -> Result<Vec<u8>, ()> {
    if !text.len().is_multiple_of(4) {
        return Err(());
    }
    let value = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let bytes = text.as_bytes();
    let mut output = Vec::with_capacity(bytes.len() / 4 * 3);
    for (index, chunk) in bytes.chunks(4).enumerate() {
        let last = index + 1 == bytes.len() / 4;
        let a = value(chunk[0]).ok_or(())?;
        let b = value(chunk[1]).ok_or(())?;
        let c = if chunk[2] == b'=' {
            if !last || chunk[3] != b'=' {
                return Err(());
            }
            None
        } else {
            Some(value(chunk[2]).ok_or(())?)
        };
        let d = if chunk[3] == b'=' {
            if !last {
                return Err(());
            }
            None
        } else {
            Some(value(chunk[3]).ok_or(())?)
        };
        output.push((a << 2) | (b >> 4));
        if let Some(c) = c {
            output.push((b << 4) | (c >> 2));
            if let Some(d) = d {
                output.push((c << 6) | d);
            }
        } else if d.is_some() {
            return Err(());
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests;
