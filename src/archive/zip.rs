use std::io::{Cursor, Read, Write};

use chrono::{Local, NaiveDateTime, TimeZone};
use nu_plugin::EngineInterface;
use nu_protocol::{LabeledError, ListStream, PipelineData, Span, Value};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, System, ZipArchive, ZipWriter};

use super::{Entry, Kind, Row, default_mode, io_error, shell_error};

/// Unix file-type bits, which `ZipFile::unix_mode` includes.
const S_IFMT: u32 = 0o170000;

pub fn read(
    bytes: Vec<u8>,
    span: Span,
    list: bool,
    engine: &EngineInterface,
) -> Result<PipelineData, LabeledError> {
    let archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| LabeledError::new(e.to_string()).with_label("reading zip archive", span))?;
    let rows = Rows {
        archive,
        index: 0,
        span,
        list,
        failed: false,
    };
    let stream = ListStream::new(rows, span, engine.signals().clone());
    Ok(PipelineData::ListStream(stream, None))
}

struct Rows {
    archive: ZipArchive<Cursor<Vec<u8>>>,
    index: usize,
    span: Span,
    list: bool,
    failed: bool,
}

impl Iterator for Rows {
    type Item = Value;

    fn next(&mut self) -> Option<Value> {
        if self.failed || self.index >= self.archive.len() {
            return None;
        }
        let index = self.index;
        self.index += 1;
        match row(&mut self.archive, index, self.list) {
            Ok(row) => Some(row.into_value(self.span)),
            Err(e) => {
                self.failed = true;
                Some(Value::error(shell_error(e, self.span), self.span))
            }
        }
    }
}

fn row(
    archive: &mut ZipArchive<Cursor<Vec<u8>>>,
    index: usize,
    list: bool,
) -> Result<Row, Box<dyn std::error::Error>> {
    let mut file = archive.by_index(index)?;
    let name = file.name()?.into_owned();
    let kind = if file.is_dir() {
        Kind::Dir
    } else if file.is_symlink() {
        Kind::Symlink
    } else {
        Kind::File
    };
    // DOS timestamps carry no zone; by convention they are the writer's local time.
    let modified = file
        .last_modified()
        .and_then(|d| NaiveDateTime::try_from(d).ok())
        .and_then(|d| Local.from_local_datetime(&d).earliest())
        .map(|d| d.fixed_offset());
    let mode = file.unix_mode().map(|m| m & !S_IFMT);
    let size = file.size();
    let mut data = Vec::new();
    let target = if kind == Kind::Symlink {
        file.read_to_end(&mut data)?;
        Some(String::from_utf8_lossy(&data).into_owned())
    } else {
        if !list {
            file.read_to_end(&mut data)?;
        }
        None
    };
    let data = if list { None } else { Some(data) };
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
    level: Option<i64>,
) -> Result<Vec<u8>, LabeledError> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for entry in entries {
        let entry = entry?;
        let mut options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(level)
            // Readers ignore the permission bits unless the entry claims a Unix origin, and
            // the default is DOS on Windows.
            .system(System::Unix)
            .unix_permissions(entry.mode.unwrap_or(default_mode(entry.kind)))
            .large_file(entry.data.len() as u64 >= u32::MAX as u64);
        if let Some(time) = entry.modified.and_then(dos_time) {
            options = options.last_modified_time(time);
        }
        match entry.kind {
            Kind::Dir => writer.add_directory(entry.name, options),
            Kind::Symlink => {
                let target = entry.target.unwrap_or_default();
                writer.add_symlink(entry.name, target, options)
            }
            _ => writer.start_file(entry.name, options).and_then(|()| {
                writer.write_all(&entry.data)?;
                Ok(())
            }),
        }
        .map_err(io_error)?;
    }
    let cursor = writer.finish().map_err(io_error)?;
    Ok(cursor.into_inner())
}

/// Dates before 1980 or after 2107 have no DOS form; the entry then keeps the default time.
fn dos_time(date: chrono::DateTime<chrono::FixedOffset>) -> Option<zip::DateTime> {
    let local = date.with_timezone(&Local).naive_local();
    zip::DateTime::try_from(local).ok()
}
