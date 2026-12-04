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
        let mut data = Vec::with_capacity(size as usize);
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
            Kind::Symlink => {
                header.set_entry_type(EntryType::Symlink);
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
