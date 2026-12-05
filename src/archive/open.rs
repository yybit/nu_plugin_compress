use std::fs::{self, Metadata};
use std::path::Path;

use chrono::{DateTime, Utc};

use super::{Kind, Row};

/// Reads `arg`, resolved against `cwd`, into archive rows stored under its final name as
/// given. A directory is walked, keeping the symlinks inside it as symlinks; `arg` itself is
/// followed if it is one. An `arg` with no final name, such as `.`, contributes its contents
/// without a prefix.
pub fn open(arg: &str, cwd: &Path, rows: &mut Vec<Row>) -> Result<(), String> {
    let path = &cwd.join(arg);
    let meta = fs::metadata(path).map_err(|e| path_error(path, e))?;
    let name = match Path::new(arg).file_name() {
        Some(name) => Some(utf8(name, path)?.to_owned()),
        None => None,
    };
    match name {
        Some(name) if meta.is_dir() => {
            rows.push(row(name.clone(), Kind::Dir, &meta, None, Some(Vec::new())));
            walk(path, Some(&name), rows)?;
        }
        Some(name) => rows.push(file_row(name, path, &meta)?),
        None if meta.is_dir() => walk(path, None, rows)?,
        None => return Err(format!("{}: names no entry", path.display())),
    }
    Ok(())
}

fn walk(dir: &Path, prefix: Option<&str>, rows: &mut Vec<Row>) -> Result<(), String> {
    let mut children = fs::read_dir(dir)
        .and_then(|entries| entries.collect::<Result<Vec<_>, _>>())
        .map_err(|e| path_error(dir, e))?;
    children.sort_by_key(|child| child.file_name());
    for child in children {
        let path = child.path();
        let file_name = child.file_name();
        let file_name = utf8(&file_name, &path)?;
        let name = match prefix {
            Some(prefix) => format!("{prefix}/{file_name}"),
            None => file_name.to_owned(),
        };
        let meta = fs::symlink_metadata(&path).map_err(|e| path_error(&path, e))?;
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&path).map_err(|e| path_error(&path, e))?;
            let target = utf8(target.as_os_str(), &path)?.replace('\\', "/");
            rows.push(row(
                name,
                Kind::Symlink,
                &meta,
                Some(target),
                Some(Vec::new()),
            ));
        } else if meta.is_dir() {
            rows.push(row(name.clone(), Kind::Dir, &meta, None, Some(Vec::new())));
            walk(&path, Some(&name), rows)?;
        } else {
            rows.push(file_row(name, &path, &meta)?);
        }
    }
    Ok(())
}

/// Reads a regular file. Anything else that is neither a directory nor a symlink, such as a
/// FIFO or a device, becomes an `other` row without contents: reading one can block or never
/// end.
fn file_row(name: String, path: &Path, meta: &Metadata) -> Result<Row, String> {
    if !meta.is_file() {
        return Ok(row(name, Kind::Other, meta, None, Some(Vec::new())));
    }
    let data = fs::read(path).map_err(|e| path_error(path, e))?;
    Ok(row(name, Kind::File, meta, None, Some(data)))
}

fn row(
    name: String,
    kind: Kind,
    meta: &Metadata,
    target: Option<String>,
    data: Option<Vec<u8>>,
) -> Row {
    let size = data.as_ref().map_or(0, |d| d.len() as u64);
    Row {
        name,
        kind,
        size,
        modified: meta
            .modified()
            .ok()
            .map(|t| DateTime::<Utc>::from(t).fixed_offset()),
        mode: disk_mode(meta),
        target,
        data,
    }
}

fn utf8<'a>(name: &'a std::ffi::OsStr, path: &Path) -> Result<&'a str, String> {
    name.to_str()
        .ok_or_else(|| format!("{}: name is not valid UTF-8", path.display()))
}

#[cfg(unix)]
fn disk_mode(meta: &Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(meta.permissions().mode() & 0o7777)
}

#[cfg(not(unix))]
fn disk_mode(_meta: &Metadata) -> Option<u32> {
    None
}

fn path_error(path: &Path, e: std::io::Error) -> String {
    format!("{}: {e}", path.display())
}
