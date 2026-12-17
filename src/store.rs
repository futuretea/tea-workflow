use crate::errors::{Result, WfError};
use crate::paths::{PathOpts, canonicalize_path, path_segment, resolve_ref, same_file, validate_runs_dir};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

pub const RUN_SCHEMA_VERSION: &str = "twl.run.v1";

/// Single atomic write entry point for all persisted run state files.
pub fn atomic_write_file(file: &Path, content: &[u8]) -> Result<()> {
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent).map_err(|e| WfError::msg(format!("cannot create dir {}: {e}", parent.display())))?;
    }
    let tmp = file.with_file_name(format!(
        "{}.{}.tmp",
        file.file_name().and_then(|n| n.to_str()).unwrap_or("state"),
        Uuid::new_v4()
    ));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600);

    let write_res = (|| -> std::io::Result<()> {
        let mut f = opts.open(&tmp)?;
        f.write_all(content)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(WfError::msg(format!("failed to write temp file {}: {e}", tmp.display())));
    }
    if let Err(e) = fs::rename(&tmp, file) {
        let _ = fs::remove_file(&tmp);
        return Err(WfError::msg(format!("failed to atomically replace {}: {e}", file.display())));
    }
    Ok(())
}

pub fn atomic_write_json<T: Serialize>(file: &Path, value: &T) -> Result<()> {
    let mut bytes =
        serde_json::to_vec_pretty(value).map_err(|e| WfError::msg(format!("failed to serialize JSON: {e}")))?;
    bytes.push(b'\n');
    atomic_write_file(file, &bytes)
}

/// Exclusive per-run advisory file lock guarding load -> validate -> save(run.json).
/// Set `create_parent = true` ONLY for `cmd_init`; existing-run commands require the run file to exist first.
pub fn with_run_lock<T, F>(run_file: &Path, create_parent: bool, f: F) -> Result<T>
where
    F: FnOnce() -> Result<T>,
{
    let lock_path = run_lock_path(run_file)?;
    let parent = lock_path.parent().ok_or_else(|| WfError::msg("invalid run file path without parent directory"))?;
    if create_parent {
        fs::create_dir_all(parent)
            .map_err(|e| WfError::msg(format!("cannot create lock dir {}: {e}", parent.display())))?;
    } else {
        let meta = fs::symlink_metadata(run_file)
            .map_err(|e| WfError::msg(format!("cannot read run state {}: {e}", run_file.display())))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(WfError::msg("run state must be a regular non-symlink file"));
        }
    }
    let lock_file = open_lock_file_no_symlink(&lock_path)?;
    lock_file.lock().map_err(|e| WfError::msg(format!("cannot acquire run lock {}: {e}", lock_path.display())))?;
    let res = f();
    let _ = lock_file.unlock();
    res
}

fn open_lock_file_no_symlink(lock_path: &Path) -> Result<File> {
    if let Ok(meta) = fs::symlink_metadata(lock_path)
        && (meta.file_type().is_symlink() || !meta.is_file())
    {
        return Err(WfError::msg(format!("refusing to follow symlink or non-file run lock: {}", lock_path.display())));
    }
    let mut create_opts = OpenOptions::new();
    create_opts.read(true).write(true).create_new(true);
    #[cfg(unix)]
    create_opts.mode(0o600);
    match create_opts.open(lock_path) {
        Ok(f) => Ok(f),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let meta = fs::symlink_metadata(lock_path)
                .map_err(|err| WfError::msg(format!("cannot stat run lock {}: {err}", lock_path.display())))?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(WfError::msg(format!(
                    "refusing to follow symlink or non-file run lock: {}",
                    lock_path.display()
                )));
            }
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(lock_path)
                .map_err(|err| WfError::msg(format!("cannot open run lock {}: {err}", lock_path.display())))?;
            verify_lock_not_swapped(&file, lock_path)?;
            Ok(file)
        }
        Err(e) => Err(WfError::msg(format!("cannot open run lock {}: {e}", lock_path.display()))),
    }
}

fn verify_lock_not_swapped(file: &File, lock_path: &Path) -> Result<()> {
    let post = fs::symlink_metadata(lock_path)
        .map_err(|e| WfError::msg(format!("cannot stat run lock {}: {e}", lock_path.display())))?;
    if post.file_type().is_symlink() || !post.is_file() {
        return Err(WfError::msg("run lock replaced by symlink"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let fmeta = file.metadata().map_err(|e| WfError::msg(format!("cannot stat opened lock: {e}")))?;
        if fmeta.dev() != post.dev() || fmeta.ino() != post.ino() {
            return Err(WfError::msg("run lock path changed during open"));
        }
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

fn run_lock_path(run_file: &Path) -> Result<PathBuf> {
    let dir = run_file.parent().ok_or_else(|| WfError::msg("invalid run file path without parent directory"))?;
    Ok(dir.join(".run.lock"))
}

pub fn load_json_no_symlink<T: DeserializeOwned>(file: &Path, label: &str) -> Result<T> {
    let meta =
        fs::symlink_metadata(file).map_err(|e| WfError::msg(format!("cannot read {label} {}: {e}", file.display())))?;
    if meta.file_type().is_symlink() {
        return Err(WfError::msg(format!("{label} must not be a symlink")));
    }
    let raw =
        fs::read_to_string(file).map_err(|e| WfError::msg(format!("cannot read {label} {}: {e}", file.display())))?;
    serde_json::from_str(&raw).map_err(|e| WfError::msg(format!("invalid {label} JSON ({}): {e}", file.display())))
}

pub fn verify_run_path(
    run_file: &Path,
    repo_root: &str,
    runs_dir: &str,
    workflow_id: &str,
    run_id: &str,
    run_ref: &str,
) -> Result<()> {
    path_segment(workflow_id)?;
    path_segment(run_id)?;
    let clean_dir = validate_runs_dir(runs_dir)?;
    if runs_dir != clean_dir {
        return Err(WfError::msg(format!("noncanonical runs_dir in run state: {runs_dir}")));
    }
    let expected = format!("{clean_dir}/{workflow_id}/{run_id}/run.json");
    if run_ref != expected {
        return Err(WfError::msg(format!("noncanonical run reference: expected {expected}, got {run_ref}")));
    }
    let real_root = canonicalize_path(Path::new(repo_root))
        .map_err(|e| WfError::msg(format!("invalid repo root {repo_root}: {e}")))?;
    verify_no_symlink_ancestors(run_file, &real_root)?;
    let canonical = resolve_ref(&real_root, &expected, PathOpts::resolve().exists_file())?;
    if !same_file(run_file, &canonical) {
        return Err(WfError::msg("state path does not match run reference"));
    }
    Ok(())
}

fn verify_no_symlink_ancestors(run_file: &Path, real_root: &Path) -> Result<()> {
    let abs = if run_file.is_absolute() {
        run_file.to_path_buf()
    } else {
        std::env::current_dir().map_err(|e| WfError::msg(format!("cannot determine current dir: {e}")))?.join(run_file)
    };
    let mut cur = abs.as_path();
    loop {
        if cur.file_name().is_none() {
            return Err(WfError::msg("run state path is outside repository root"));
        }
        let meta = fs::symlink_metadata(cur)
            .map_err(|e| WfError::msg(format!("cannot stat run state path {}: {e}", cur.display())))?;
        if meta.file_type().is_symlink() {
            return Err(WfError::msg(format!("symlinked run state path is not allowed: {}", cur.display())));
        }
        if same_file(cur, real_root) {
            return Ok(());
        }
        cur = cur.parent().ok_or_else(|| WfError::msg("run state path is outside repository root"))?;
    }
}
