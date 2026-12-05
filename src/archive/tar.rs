use std::io::Read;
use std::sync::mpsc;

use chrono::DateTime;
use nu_plugin::EngineInterface;
use nu_protocol::{LabeledError, ListStream, PipelineData, Span, Value};
use tar::{Archive, Builder, EntryType, Header};

use super::{Entry, Kind, Row, default_mode, io_error, shell_error};

/// Streams the rows of a tar archive. A thread walks the archive because `tar::Entries`
/// borrows the archive, so it can't be returned as a `'static` iterator.
pub fn read(
    reader: Box<dyn Read + Send>,
    span: Span,
    list: bool,
    engine: &EngineInterface,
) -> PipelineData {
    let (tx, rx) = mpsc::sync_channel(16);
    std::thread::spawn(move || {
        let mut archive = Archive::new(reader);
        let entries = match archive.entries() {
            Ok(entries) => entries,
            Err(e) => {
                let _ = tx.send(Value::error(shell_error(e, span), span));
                return;
            }
        };
        for entry in entries {
            let value = match entry.and_then(|e| row(e, list)) {
                Ok(row) => row.into_value(span),
                Err(e) => Value::error(shell_error(e, span), span),
            };
            let failed = value.is_error();
            if tx.send(value).is_err() || failed {
                return;
            }
        }
    });
    let stream = ListStream::new(rx.into_iter(), span, engine.signals().clone());
    PipelineData::ListStream(stream, None)
}

fn row<R: Read>(mut entry: tar::Entry<'_, R>, list: bool) -> std::io::Result<Row> {
    let header = entry.header();
    let kind = match header.entry_type() {
        EntryType::Regular | EntryType::Continuous => Kind::File,
        EntryType::Directory => Kind::Dir,
        EntryType::Symlink => Kind::Symlink,
        EntryType::Link => Kind::Hardlink,
        _ => Kind::Other,
    };
    let modified = header
        .mtime()
        .ok()
        .and_then(|t| DateTime::from_timestamp(t as i64, 0))
        .map(|d| d.fixed_offset());
    let mode = header.mode().ok().map(|m| m & 0o7777);
    let name = entry.path()?.to_string_lossy().into_owned();
    let target = entry.link_name()?.map(|t| t.to_string_lossy().into_owned());
    let size = entry.size();
    let data = if list {
        None
    } else {
        // Not preallocated from `size`: the header is untrusted and can claim any size.
        let mut data = Vec::new();
        entry.read_to_end(&mut data)?;
        Some(data)
    };
    Ok(Row {
        name,
        kind,
        size,
        modified,
        mode,
        target,
        data,
    })
}

pub fn write(
    entries: impl Iterator<Item = Result<Entry, LabeledError>>,
) -> Result<Vec<u8>, LabeledError> {
    let mut builder = Builder::new(Vec::new());
    for entry in entries {
        let entry = entry?;
        let mut header = Header::new_gnu();
        header.set_mode(entry.mode.unwrap_or(default_mode(entry.kind)));
        let mtime = entry.modified.map_or(0, |d| d.timestamp().max(0) as u64);
        header.set_mtime(mtime);
        match entry.kind {
            Kind::Dir => {
                header.set_entry_type(EntryType::Directory);
                header.set_size(0);
                builder
                    .append_data(&mut header, format!("{}/", entry.name), std::io::empty())
                    .map_err(io_error)?;
            }
            Kind::Symlink | Kind::Hardlink => {
                let entry_type = match entry.kind {
                    Kind::Symlink => EntryType::Symlink,
                    _ => EntryType::Link,
                };
                header.set_entry_type(entry_type);
                header.set_size(0);
                let target = entry.target.unwrap_or_default();
                builder
                    .append_link(&mut header, &entry.name, target)
                    .map_err(io_error)?;
            }
            _ => {
                header.set_entry_type(EntryType::Regular);
                header.set_size(entry.data.len() as u64);
                builder
                    .append_data(&mut header, &entry.name, entry.data.as_slice())
                    .map_err(io_error)?;
            }
        }
    }
    builder.into_inner().map_err(io_error)
}

#[cfg(test)]
mod tests {
    use nu_protocol::Span;

    use super::*;

    fn rows(bytes: &[u8]) -> Vec<std::io::Result<Row>> {
        let mut archive = Archive::new(bytes);
        let entries = archive.entries().unwrap();
        entries
            .take(16)
            .map(|entry| entry.and_then(|e| row(e, false)))
            .collect()
    }

    fn entry(name: &str, kind: Kind, data: &[u8], target: Option<&str>) -> Entry {
        Entry {
            name: name.into(),
            kind,
            data: data.to_vec(),
            modified: None,
            mode: Some(0o640),
            target: target.map(String::from),
        }
    }

    fn table() -> Vec<Entry> {
        vec![
            entry("d", Kind::Dir, b"", None),
            entry("d/a.txt", Kind::File, b"hi", None),
            entry("s", Kind::Symlink, b"", Some("d/a.txt")),
            entry("h", Kind::Hardlink, b"", Some("d/a.txt")),
        ]
    }

    #[test]
    fn round_trip() {
        let bytes = write(table().into_iter().map(Ok)).unwrap();
        let rows: Vec<Row> = rows(&bytes).into_iter().map(Result::unwrap).collect();
        let summary: Vec<_> = rows
            .iter()
            .map(|r| {
                (
                    r.name.trim_end_matches('/'),
                    r.kind.as_str(),
                    r.target.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("d", "dir", None),
                ("d/a.txt", "file", None),
                ("s", "symlink", Some("d/a.txt")),
                ("h", "hardlink", Some("d/a.txt")),
            ]
        );
        assert_eq!(rows[1].data.as_deref(), Some(&b"hi"[..]));
        assert_eq!(rows[1].mode, Some(0o640));
    }

    #[test]
    fn hardlink_extracts() {
        let bytes = write(table().into_iter().map(Ok)).unwrap();
        let span = Span::test_data();
        let values = rows(&bytes)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|r| r.kind != Kind::Symlink)
            .map(|r| r.into_value(span));
        let dest = tempfile::tempdir().unwrap();
        super::super::save::save(values, dest.path(), false).unwrap();
        assert_eq!(std::fs::read(dest.path().join("h")).unwrap(), b"hi");
    }

    #[test]
    fn untrusted_size_is_an_error() {
        let mut header = Header::new_gnu();
        header.set_path("big").unwrap();
        header.set_size(1 << 62);
        header.set_cksum();
        let mut bytes = header.as_bytes().to_vec();
        bytes.extend_from_slice(&[b'x'; 1024]);
        assert!(rows(&bytes).iter().any(Result::is_err));
    }
}
