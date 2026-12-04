use std::fs::{self, File, FileTimes};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use nu_protocol::{LabeledError, Record, Value};

use super::{archive_name, parse_mode};

/// Writes rows shaped like those of `from tar`/`from zip` as files under `dest`, creating it if
/// needed. An entry that would land outside `dest`, directly or through a symlink, is an error.
/// Existing files and symlinks are replaced only with `force`.
pub fn save(
    rows: impl Iterator<Item = Value>,
    dest: &Path,
    force: bool,
) -> Result<(), LabeledError> {
    fs::create_dir_all(dest).map_err(|e| LabeledError::new(path_error(dest, e)))?;
    let root = dest
        .canonicalize()
        .map_err(|e| LabeledError::new(path_error(dest, e)))?;
    // Applied last, so that a read-only directory can still be filled.
    let mut dir_modes = Vec::new();
    for value in rows {
        let span = value.span();
        let err = |msg: String| LabeledError::new(msg.clone()).with_label(msg, span);
        let record = match value {
            Value::Record { val, .. } => val.into_owned(),
            Value::Error { error, .. } => return Err((*error).into()),
            v => {
                return Err(err(format!(
                    "entries must be records, got {}",
                    v.get_type()
                )));
            }
        };
        if let Some(dir_mode) = save_one(&record, &root, force).map_err(err)? {
            dir_modes.push(dir_mode);
        }
    }
    for (path, mode) in dir_modes.into_iter().rev() {
        ensure_inside(&path, &root).map_err(LabeledError::new)?;
        set_mode(&path, mode).map_err(|e| LabeledError::new(path_error(&path, e)))?;
    }
    Ok(())
}

/// Returns the directory and its mode when the mode is to be set after extraction.
fn save_one(record: &Record, root: &Path, force: bool) -> Result<Option<(PathBuf, u32)>, String> {
    let field = |key: &str| record.get(key).filter(|v| !v.is_nothing());
    let string = |key: &str| match field(key) {
        Some(Value::String { val, .. }) => Ok(Some(val.as_str())),
        Some(_) => Err(format!("'{key}' must be a string")),
        None => Ok(None),
    };
    let name = string("name")?.ok_or("entry record needs a string 'name'")?;
    let relative = relative_path(name)?;
    let named = |e: std::io::Error| format!("{name}: {e}");
    let mode = match field("mode") {
        Some(Value::Int { val, .. }) => Some(*val as u32 & 0o7777),
        Some(Value::String { val, .. }) => {
            Some(parse_mode(val).ok_or_else(|| format!("invalid mode '{val}'"))?)
        }
        Some(_) => return Err("'mode' must be an int or 'rwxr-xr-x'".into()),
        None => None,
    };

    let kind = string("type")?.unwrap_or("file");
    if kind == "dir" {
        let path = create_dirs_inside(root, &relative, name)?;
        return Ok(mode.map(|m| (path, m)));
    }
    let parent = create_dirs_inside(root, relative.parent().unwrap_or(Path::new("")), name)?;
    let path = parent.join(relative.file_name().expect("normal components only"));

    match kind {
        "file" => {
            let data = match field("data") {
                Some(Value::Binary { val, .. }) => val.as_slice(),
                Some(Value::String { val, .. }) => val.as_bytes(),
                Some(_) => return Err("'data' must be binary or a string".into()),
                None => return Err(format!("'{name}' has no data")),
            };
            clear(&path, force, name)?;
            let mut file = File::create(&path).map_err(named)?;
            file.write_all(data).map_err(named)?;
            if let Some(Value::Date { val, .. }) = field("modified") {
                let time = SystemTime::from(*val);
                file.set_times(FileTimes::new().set_modified(time))
                    .map_err(named)?;
            }
            if let Some(mode) = mode {
                set_mode(&path, mode).map_err(named)?;
            }
        }
        "symlink" => {
            let target = string("target")?.ok_or(format!("symlink '{name}' has no target"))?;
            let depth = parent
                .strip_prefix(root)
                .expect("create_dirs_inside resolves inside root")
                .components()
                .count();
            if !link_stays_inside(depth, target) {
                return Err(format!("symlink '{name}' points outside: '{target}'"));
            }
            clear(&path, force, name)?;
            symlink(target, &path).map_err(named)?;
        }
        "hardlink" => {
            let target = string("target")?.ok_or(format!("hardlink '{name}' has no target"))?;
            let source = root.join(relative_path(target)?);
            ensure_inside(&source, root)?;
            if !fs::symlink_metadata(&source).map_err(named)?.is_file() {
                return Err(format!(
                    "hardlink '{name}' must point to a file: '{target}'"
                ));
            }
            clear(&path, force, name)?;
            fs::hard_link(&source, &path).map_err(named)?;
        }
        other => return Err(format!("cannot write '{name}' of type '{other}'")),
    }
    Ok(None)
}

fn relative_path(name: &str) -> Result<PathBuf, String> {
    archive_name(name).map(PathBuf::from)
}

/// Creates `relative` under `root` one directory at a time, refusing to pass through anything
/// that resolves outside `root`, and returns the directory's resolved path.
fn create_dirs_inside(root: &Path, relative: &Path, name: &str) -> Result<PathBuf, String> {
    let mut dir = root.to_path_buf();
    for component in relative.components() {
        let next = dir.join(component);
        match fs::symlink_metadata(&next) {
            Ok(meta) if meta.file_type().is_symlink() => {
                ensure_inside(&next, root)?;
                dir = next.canonicalize().map_err(|e| format!("{name}: {e}"))?;
                if !dir.is_dir() {
                    return Err(format!(
                        "{name}: {} is not a directory",
                        component.as_os_str().display()
                    ));
                }
            }
            Ok(meta) if meta.is_dir() => dir = next,
            Ok(_) => {
                return Err(format!(
                    "{name}: {} is not a directory",
                    component.as_os_str().display()
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&next).map_err(|e| format!("{name}: {e}"))?;
                dir = next;
            }
            Err(e) => return Err(format!("{name}: {e}")),
        }
    }
    Ok(dir)
}

/// Whether a symlink whose real directory is `depth` levels below the destination root resolves
/// inside the root. '..' is allowed only before any name: after one, it could step back out
/// through a symlink, which a check on the text alone can't see. A target that only descends
/// stays inside, since every symlink it passes through was checked the same way.
fn link_stays_inside(mut depth: usize, target: &str) -> bool {
    let mut descended = false;
    for component in Path::new(target).components() {
        match component {
            Component::Normal(_) => descended = true,
            Component::CurDir => {}
            Component::ParentDir if depth > 0 && !descended => depth -= 1,
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    true
}

/// Fails unless `path`, with any symlinks in it resolved, is inside `root`.
fn ensure_inside(path: &Path, root: &Path) -> Result<(), String> {
    let resolved = path.canonicalize().map_err(|e| path_error(path, e))?;
    if resolved.starts_with(root) {
        Ok(())
    } else {
        Err(format!(
            "{} resolves outside the destination",
            path.display()
        ))
    }
}

/// Removes an existing file or symlink at `path` so that writing it does not follow a link.
fn clear(path: &Path, force: bool, name: &str) -> Result<(), String> {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    if meta.is_dir() {
        return Err(format!("{name}: is a directory"));
    }
    if !force {
        return Err(format!("{name}: already exists; use --force to overwrite"));
    }
    // A Windows directory symlink is removed as a directory.
    fs::remove_file(path)
        .or_else(|e| fs::remove_dir(path).map_err(|_| e))
        .map_err(|e| format!("{name}: {e}"))
}

#[cfg(unix)]
fn symlink(target: &str, path: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, path)
}

#[cfg(windows)]
fn symlink(target: &str, path: &Path) -> std::io::Result<()> {
    let target = target.replace('/', "\\");
    let resolved = path.parent().map(|p| p.join(&target));
    if resolved.is_some_and(|p| p.is_dir()) {
        std::os::windows::fs::symlink_dir(target, path)
    } else {
        std::os::windows::fs::symlink_file(target, path)
    }
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

fn path_error(path: &Path, e: std::io::Error) -> String {
    format!("{}: {e}", path.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_targets() {
        assert!(link_stays_inside(2, "c"));
        assert!(link_stays_inside(2, "../../c"));
        assert!(!link_stays_inside(2, "b/../c"));
        assert!(!link_stays_inside(0, "b/.."));
        assert!(!link_stays_inside(2, "../../../c"));
        assert!(!link_stays_inside(2, "/etc"));
        assert!(!link_stays_inside(0, ".."));
    }
}
