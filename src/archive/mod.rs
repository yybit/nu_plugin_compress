mod detect;
mod open;
mod save;
mod tar;
mod zip;

use std::io::{Cursor, Read};
use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, FixedOffset, Utc};
use nu_plugin::{EngineInterface, EvaluatedCall, PluginCommand};
use nu_protocol::{
    ByteStream, Category, Example, LabeledError, ListStream, PipelineData, Record, ShellError,
    Signature, Span, Spanned, SyntaxShape, Type, Value,
};

use crate::CompressPlugin;

pub enum ArchiveCommand {
    Open,
    Save,
    FromArchive,
    FromTar,
    FromZip,
    ToTar,
    ToZip,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    File,
    Dir,
    Symlink,
    Hardlink,
    Other,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::File => "file",
            Kind::Dir => "dir",
            Kind::Symlink => "symlink",
            Kind::Hardlink => "hardlink",
            Kind::Other => "other",
        }
    }
}

/// An archive member as `from tar`/`from zip` report it and `to tar`/`to zip` write it.
pub struct Entry {
    pub name: String,
    pub kind: Kind,
    pub data: Vec<u8>,
    pub modified: Option<DateTime<FixedOffset>>,
    /// Permission bits only, without the file-type bits.
    pub mode: Option<u32>,
    pub target: Option<String>,
}

/// One row of `from tar`/`from zip`; `data` is `None` under `--list`.
pub struct Row {
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    pub modified: Option<DateTime<FixedOffset>>,
    pub mode: Option<u32>,
    pub target: Option<String>,
    pub data: Option<Vec<u8>>,
}

impl Row {
    fn into_value(self, span: Span) -> Value {
        let mut record = Record::new();
        record.push("name", Value::string(self.name, span));
        record.push("type", Value::string(self.kind.as_str(), span));
        record.push("size", Value::filesize(self.size as i64, span));
        record.push(
            "modified",
            self.modified
                .map_or(Value::nothing(span), |d| Value::date(d, span)),
        );
        record.push(
            "mode",
            self.mode.map_or(Value::nothing(span), |m| {
                Value::string(format_mode(m), span)
            }),
        );
        record.push(
            "target",
            self.target
                .map_or(Value::nothing(span), |t| Value::string(t, span)),
        );
        if let Some(data) = self.data {
            record.push("data", Value::binary(data, span));
        }
        Value::record(record, span)
    }
}

impl PluginCommand for ArchiveCommand {
    type Plugin = CompressPlugin;

    fn name(&self) -> &str {
        match self {
            ArchiveCommand::Open => "archive open",
            ArchiveCommand::Save => "archive save",
            ArchiveCommand::FromArchive => "from archive",
            ArchiveCommand::FromTar => "from tar",
            ArchiveCommand::FromZip => "from zip",
            ArchiveCommand::ToTar => "to tar",
            ArchiveCommand::ToZip => "to zip",
        }
    }

    fn signature(&self) -> Signature {
        let signature = Signature::build(PluginCommand::name(self))
            .allow_variants_without_examples(true)
            .category(Category::Experimental);
        match self {
            ArchiveCommand::Open => signature
                .rest(
                    "paths",
                    SyntaxShape::Filepath,
                    "Files and directories to read.",
                )
                .input_output_types(vec![(Type::Nothing, Type::table())]),
            ArchiveCommand::Save => signature
                .required(
                    "directory",
                    SyntaxShape::Directory,
                    "Where to write the entries, created if missing; `.` for the current \
                     directory.",
                )
                .switch("force", "Overwrite existing files and symlinks.", Some('f'))
                .input_output_types(vec![
                    (Type::table(), Type::Nothing),
                    (Type::List(Box::new(Type::Any)), Type::Nothing),
                    (Type::Binary, Type::Nothing),
                ]),
            ArchiveCommand::FromArchive | ArchiveCommand::FromTar | ArchiveCommand::FromZip => {
                signature
                    .switch("list", "Omit entry contents (the data column).", Some('l'))
                    .input_output_types(vec![(Type::Binary, Type::table())])
            }
            ArchiveCommand::ToTar => signature.input_output_types(to_types()),
            ArchiveCommand::ToZip => signature
                .named(
                    "level",
                    SyntaxShape::Int,
                    "deflate level, 0-9; default 6.",
                    Some('l'),
                )
                .input_output_types(to_types()),
        }
    }

    fn description(&self) -> &str {
        match self {
            ArchiveCommand::Open => "Read files and directories into an archive table.",
            ArchiveCommand::Save => "Write an archive or archive table to a directory.",
            ArchiveCommand::FromArchive => {
                "List the entries of a zip or tar archive, with their contents."
            }
            ArchiveCommand::FromTar => "List the entries of a tar archive, with their contents.",
            ArchiveCommand::FromZip => "List the entries of a zip archive, with their contents.",
            ArchiveCommand::ToTar => "Create a tar archive from an archive table.",
            ArchiveCommand::ToZip => "Create a zip archive from an archive table.",
        }
    }

    fn extra_description(&self) -> &str {
        match self {
            ArchiveCommand::Open => {
                "Each path is stored under its own name and directories are read recursively: \
                 `archive open src` gives entries named src, src/main.rs and so on, while \
                 `archive open .` gives the current directory's contents without a prefix. \
                 Symlinks inside a directory are kept as symlinks; a symlink given as a path is \
                 followed. The rows have the columns of `from tar` and `from zip`, so `to tar`, \
                 `to zip` and `save x.zip` take them."
            }
            ArchiveCommand::Save => {
                "Input is archive bytes, read as `from archive` reads them, or the archive table \
                 as `from archive` and `archive open` report it: name, type (file, dir, symlink \
                 or hardlink; default file), data, and optionally modified, mode and target. Entries with absolute names or names \
                 containing '..' are rejected, as are symlinks whose target leads outside the \
                 directory and writes through a symlink that does. Modes are applied on Unix \
                 only."
            }
            ArchiveCommand::FromArchive => {
                "The format is read from the data: zip, or tar either plain or compressed with \
                 gzip, zstd, xz or bzip2. Each row has name, type, size, modified, mode, target \
                 (for symlinks) and data. Names are reported as stored, so they can be absolute \
                 or contain '..'; `archive save` rejects those."
            }
            ArchiveCommand::FromTar | ArchiveCommand::FromZip => {
                "Each row has name, type, size, modified, mode, target (for symlinks) and data. \
                 Names are reported as stored, so they can be absolute or contain '..'; \
                 `archive save` rejects those."
            }
            ArchiveCommand::ToTar | ArchiveCommand::ToZip => {
                "Input is the archive table, as `from tar`, `from zip` and `archive open` report \
                 it. A row needs a name and, for a file, data (binary or string); type (file, \
                 dir, symlink or hardlink; default file), modified, mode (int or 'rwxr-xr-x') \
                 and target (for links) are optional. Zip has no hardlinks, so `to zip` rejects \
                 them. Modes are reported as the nine rwx bits, so setuid, setgid and sticky \
                 bits are lost on a round trip. Nothing is read from disk: use `archive open` for that. Names are \
                 stored with '/' separators; absolute names and names containing '..' are \
                 rejected."
            }
        }
    }

    fn examples(&self) -> Vec<Example<'_>> {
        let example = |example, description| Example {
            example,
            description,
            result: None,
        };
        match self {
            ArchiveCommand::Open => vec![
                example("archive open src | save src.zip", "Zip a directory"),
                example(
                    "archive open src | to tar | to zst | save src.tar.zst",
                    "Create a compressed tar of a directory",
                ),
                example(
                    "archive open . | where name !~ '^target' | save project.zip",
                    "Zip the current directory's contents, leaving some out",
                ),
            ],
            ArchiveCommand::Save => vec![
                example(
                    "open src.zip | archive save .",
                    "Unzip into the current directory",
                ),
                example(
                    "open --raw src.tar.zst | archive save out",
                    "Extract a compressed tar into out",
                ),
                example(
                    "http get https://example.com/release.zip | archive save out",
                    "Download and extract an archive, whether or not http get converted it",
                ),
            ],
            ArchiveCommand::FromArchive => vec![
                example(
                    "http get --raw https://example.com/release.tar.gz | from archive --list",
                    "List a downloaded archive of any supported format",
                ),
                example(
                    "open --raw src.tar.xz | from archive | where name =~ '\\.rs$' | archive save out",
                    "Extract only some entries",
                ),
            ],
            ArchiveCommand::FromTar => vec![
                example(
                    "open src.tar.zst | from tar --list",
                    "List a compressed tar",
                ),
                example(
                    "open --raw src.tar | from tar | where name == src/main.rs | get 0.data | decode",
                    "Read one entry",
                ),
            ],
            ArchiveCommand::FromZip => vec![
                example(
                    "http get --raw https://example.com/release.zip | from zip --list",
                    "List a zip; open and http get already run from zip unless given --raw",
                ),
                example(
                    "open src.zip | where name == src/main.rs | get 0.data | decode",
                    "Read one entry",
                ),
            ],
            ArchiveCommand::ToTar => vec![
                example(
                    "archive open src | to tar | to gz | save src.tar.gz",
                    "Create a gzipped tar of a directory",
                ),
                example(
                    "[{name: notes/a.txt, data: hello}, {name: run.sh, data: 'echo hi', mode: rwxr-xr-x}] | to tar",
                    "Create a tar from data in memory",
                ),
            ],
            ArchiveCommand::ToZip => vec![
                example(
                    "archive open src | to zip --level 9 | save src.zip",
                    "Zip a directory with maximum compression",
                ),
                example(
                    "open release.tar.gz | from tar | to zip | save release.zip",
                    "Convert a tar to a zip",
                ),
            ],
        }
    }

    fn run(
        &self,
        _plugin: &Self::Plugin,
        engine: &EngineInterface,
        call: &EvaluatedCall,
        input: PipelineData,
    ) -> Result<PipelineData, LabeledError> {
        match self {
            ArchiveCommand::Open => {
                let paths: Vec<Spanned<String>> = call.rest(0)?;
                if paths.is_empty() {
                    return Err(LabeledError::new("no paths given")
                        .with_label("needs at least one path", call.head));
                }
                let cwd = PathBuf::from(engine.get_current_dir()?);
                let mut rows = Vec::new();
                for path in &paths {
                    open::open(&path.item, &cwd, &mut rows)
                        .map_err(|e| LabeledError::new(e.clone()).with_label(e, path.span))?;
                }
                let span = call.head;
                let values = rows.into_iter().map(move |row| row.into_value(span));
                let stream = ListStream::new(values, span, engine.signals().clone());
                Ok(PipelineData::ListStream(stream, None))
            }
            ArchiveCommand::Save => {
                let dir: Spanned<String> = call.req(0)?;
                let force = call.has_flag("force")?;
                let dest = PathBuf::from(engine.get_current_dir()?).join(&dir.item);
                let rows = match input {
                    PipelineData::ByteStream(..) | PipelineData::Value(Value::Binary { .. }, _) => {
                        let (reader, span) = input_reader(input, call)?;
                        decode(reader, span, false, engine)?
                    }
                    table => table,
                };
                save::save(rows.into_iter(), &dest, force)?;
                Ok(PipelineData::empty())
            }
            ArchiveCommand::FromArchive => {
                let list = call.has_flag("list")?;
                let (reader, span) = input_reader(input, call)?;
                decode(reader, span, list, engine)
            }
            ArchiveCommand::FromTar => {
                let list = call.has_flag("list")?;
                let (reader, span) = input_reader(input, call)?;
                Ok(tar::read(reader, span, list, engine))
            }
            ArchiveCommand::FromZip => {
                let list = call.has_flag("list")?;
                let (reader, span) = input_reader(input, call)?;
                read_zip(reader, span, list, engine)
            }
            ArchiveCommand::ToTar => {
                let entries = input.into_iter().map(entry_from_value);
                let bytes = tar::write(entries)?;
                Ok(binary_stream(bytes, call.head, engine))
            }
            ArchiveCommand::ToZip => {
                let level: Option<i64> = call.get_flag("level")?;
                let entries = input.into_iter().map(entry_from_value);
                let bytes = zip::write(entries, level)?;
                Ok(binary_stream(bytes, call.head, engine))
            }
        }
    }
}

fn to_types() -> Vec<(Type, Type)> {
    vec![
        (Type::table(), Type::Binary),
        (Type::List(Box::new(Type::Any)), Type::Binary),
        (Type::record(), Type::Binary),
    ]
}

/// A byte stream rather than a binary value, so that `save x.zip` writes it as is instead of
/// passing it to `to zip` again.
fn binary_stream(bytes: Vec<u8>, span: Span, engine: &EngineInterface) -> PipelineData {
    let stream = ByteStream::read_binary(bytes, span, engine.signals().clone());
    PipelineData::ByteStream(stream, None)
}

/// Reads an archive of the format `detect` finds into archive table rows.
fn decode(
    reader: Box<dyn Read + Send>,
    span: Span,
    list: bool,
    engine: &EngineInterface,
) -> Result<PipelineData, LabeledError> {
    let (format, reader) = detect::detect(reader)
        .map_err(|e| LabeledError::new(e.to_string()).with_label("reading archive", span))?;
    match format {
        detect::Format::Tar => Ok(tar::read(reader, span, list, engine)),
        detect::Format::Zip => read_zip(reader, span, list, engine),
    }
}

/// Zip keeps its index at the end, so the whole archive is read first.
fn read_zip(
    mut reader: Box<dyn Read + Send>,
    span: Span,
    list: bool,
    engine: &EngineInterface,
) -> Result<PipelineData, LabeledError> {
    let mut bytes = Vec::new();
    reader
        .read_to_end(&mut bytes)
        .map_err(|e| LabeledError::new(e.to_string()).with_label("reading input", span))?;
    zip::read(bytes, span, list, engine)
}

fn input_reader(
    input: PipelineData,
    call: &EvaluatedCall,
) -> Result<(Box<dyn Read + Send>, Span), LabeledError> {
    match input {
        PipelineData::ByteStream(stream, _) => {
            let span = stream.span();
            let reader = stream
                .reader()
                .ok_or_else(|| LabeledError::new("empty input").with_label("no data", span))?;
            Ok((Box::new(reader), span))
        }
        PipelineData::Value(
            Value::Binary {
                val, internal_span, ..
            },
            _,
        ) => Ok((Box::new(Cursor::new(val)), internal_span)),
        v => Err(
            LabeledError::new(format!("requires binary input, got {}", v.get_type()))
                .with_label("Expected binary from pipeline", call.head),
        ),
    }
}

/// Turns a row of the archive table into an entry for `to tar`/`to zip`. Nothing is read from
/// disk: a file needs its data and a symlink its target.
fn entry_from_value(value: Value) -> Result<Entry, LabeledError> {
    let span = value.span();
    let err = |msg: String| LabeledError::new(msg.clone()).with_label(msg, span);
    let record = match value {
        Value::Record { val, .. } => val.into_owned(),
        Value::Error { error, .. } => return Err((*error).into()),
        Value::String { .. } => {
            return Err(err(
                "entries must be records; `archive open` reads files from disk".into(),
            ));
        }
        v => {
            return Err(err(format!(
                "entries must be records, got {}",
                v.get_type()
            )));
        }
    };

    let name = match record.get("name") {
        Some(Value::String { val, .. }) => archive_name(val).map_err(err)?,
        _ => return Err(err("entry record needs a string 'name'".into())),
    };
    let field = |key: &str| record.get(key).filter(|v| !v.is_nothing());
    let modified = match field("modified") {
        Some(Value::Date { val, .. }) => *val,
        Some(_) => return Err(err("'modified' must be a date".into())),
        None => Utc::now().fixed_offset(),
    };
    let mode = match field("mode") {
        Some(Value::Int { val, .. }) => Some(*val as u32 & 0o7777),
        Some(Value::String { val, .. }) => {
            Some(parse_mode(val).ok_or_else(|| err(format!("invalid mode '{val}'")))?)
        }
        Some(_) => return Err(err("'mode' must be an int or 'rwxr-xr-x'".into())),
        None => None,
    };
    let kind = match field("type") {
        Some(Value::String { val, .. }) => match val.as_str() {
            "file" => Kind::File,
            "dir" => Kind::Dir,
            "symlink" => Kind::Symlink,
            "hardlink" => Kind::Hardlink,
            other => return Err(err(format!("unsupported entry type '{other}'"))),
        },
        Some(_) => return Err(err("'type' must be a string".into())),
        None => Kind::File,
    };
    let target = match field("target") {
        Some(Value::String { val, .. }) => Some(val.clone()),
        Some(_) => return Err(err("'target' must be a string".into())),
        None => None,
    };

    // The type decides before data does: directory and link rows carry an empty data column.
    let (data, target) = match kind {
        Kind::Dir => (Vec::new(), None),
        Kind::Symlink | Kind::Hardlink if target.is_some() => (Vec::new(), target),
        Kind::Symlink | Kind::Hardlink => {
            return Err(err(format!("{} '{name}' has no target", kind.as_str())));
        }
        _ => match field("data") {
            Some(data) => (
                data.coerce_binary().map_err(LabeledError::from)?.to_vec(),
                None,
            ),
            None => return Err(err(format!("'{name}' has no data"))),
        },
    };
    Ok(Entry {
        name,
        kind,
        data,
        modified: Some(modified),
        mode,
        target,
    })
}

pub fn default_mode(kind: Kind) -> u32 {
    match kind {
        Kind::Dir => 0o755,
        _ => 0o644,
    }
}

/// Turns an entry name into the '/'-separated relative path stored in an archive, with no '.'
/// components. Directories get no trailing '/' here; writers add it.
fn archive_name(name: &str) -> Result<String, String> {
    let mut parts = Vec::new();
    for component in Path::new(name).components() {
        match component {
            Component::Normal(part) => parts.push(
                part.to_str()
                    .ok_or_else(|| format!("'{name}' is not valid UTF-8"))?,
            ),
            Component::CurDir => {}
            Component::ParentDir => return Err(format!("'{name}' contains '..'")),
            Component::RootDir | Component::Prefix(_) => {
                return Err(format!("'{name}' is an absolute path"));
            }
        }
    }
    if parts.is_empty() {
        return Err(format!("'{name}' names no entry"));
    }
    Ok(parts.join("/"))
}

/// Formats the permission bits in the 9-character `ls -l` form, such as `rwxr-xr-x`.
fn format_mode(mode: u32) -> String {
    (0..9)
        .map(|i| {
            if mode & (0o400 >> i) != 0 {
                b"rwx"[i % 3] as char
            } else {
                '-'
            }
        })
        .collect()
}

/// Parses the 9-character `ls -l` form, such as `rwxr-xr-x`.
fn parse_mode(text: &str) -> Option<u32> {
    let bytes = text.as_bytes();
    if bytes.len() != 9 {
        return None;
    }
    let mut mode = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let expected = b"rwx"[i % 3];
        mode <<= 1;
        if b == expected {
            mode |= 1;
        } else if b != b'-' {
            return None;
        }
    }
    Some(mode)
}

fn io_error(e: impl std::fmt::Display) -> LabeledError {
    LabeledError::new(e.to_string())
}

fn shell_error(e: impl std::fmt::Display, span: Span) -> ShellError {
    LabeledError::new(e.to_string())
        .with_label("reading archive", span)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_names() {
        assert_eq!(archive_name("a/./b").unwrap(), "a/b");
        assert_eq!(archive_name("dir/").unwrap(), "dir");
        assert!(archive_name("a/../b").is_err());
        assert!(archive_name(".").is_err());
        assert!(archive_name("/etc/passwd").is_err());
    }

    #[cfg(windows)]
    #[test]
    fn archive_names_windows() {
        assert_eq!(archive_name(r"a\b").unwrap(), "a/b");
        assert!(archive_name(r"C:\elsewhere\x").is_err());
        assert!(archive_name(r"\x").is_err());
    }

    #[test]
    fn modes() {
        assert_eq!(parse_mode("rwxr-xr-x"), Some(0o755));
        assert_eq!(parse_mode("rw-r--r--"), Some(0o644));
        assert_eq!(parse_mode("rwxrwxrwz"), None);
        assert_eq!(parse_mode("rwx"), None);
        assert_eq!(format_mode(0o755), "rwxr-xr-x");
        assert_eq!(format_mode(0o4640), "rw-r-----");
    }
}
