use crate::errors::{Result, WfError};
use regex::Regex;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const DEFAULT_RUNS_DIR: &str = ".tea-workflow/runs";

fn line_anchor_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r":\d+(?::\d+)?(?:-\d+(?::\d+)?)?$").expect("valid regex"))
}

fn hash_anchor_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"#[^/]*$").expect("valid regex"))
}

fn segment_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]*$").expect("valid regex"))
}

#[derive(Debug, Clone)]
pub struct ResolvedPath {
    pub ref_path: String,
    pub abs: PathBuf,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PathOpts {
    pub allow_line_anchor: bool,
    pub exists: bool,
    pub file: bool,
    pub allow_dot: bool,
}

impl PathOpts {
    pub fn canonical() -> Self {
        Self { allow_line_anchor: true, exists: false, file: false, allow_dot: true }
    }

    pub fn resolve() -> Self {
        Self { allow_line_anchor: false, exists: false, file: false, allow_dot: true }
    }

    pub fn exists_file(mut self) -> Self {
        self.exists = true;
        self.file = true;
        self
    }

    pub fn exists_any(mut self) -> Self {
        self.exists = true;
        self
    }

    pub fn no_line_anchor(mut self) -> Self {
        self.allow_line_anchor = false;
        self
    }
}

pub fn strip_outer_wrapper(raw: &str) -> String {
    let mut val = raw.trim().to_string();
    loop {
        let bytes = val.as_bytes();
        if bytes.len() >= 2
            && ((bytes[0] == b'`' && bytes[bytes.len() - 1] == b'`')
                || (bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
                || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
        {
            val = val[1..val.len() - 1].trim().to_string();
        } else {
            break;
        }
    }
    val
}

pub fn path_segment(value: &str) -> Result<&str> {
    if !segment_re().is_match(value) {
        return Err(WfError::msg(format!("invalid path segment: {value}")));
    }
    Ok(value)
}

fn runs_dir_seg_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\.?[A-Za-z0-9][A-Za-z0-9._-]*$").expect("valid regex"))
}

pub fn validate_runs_dir(raw: &str) -> Result<String> {
    let trimmed = strip_outer_wrapper(raw).trim_end_matches('/').to_string();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(WfError::msg(format!("invalid runs_dir: {raw}")));
    }
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.is_empty() || parts.iter().any(|p| !runs_dir_seg_re().is_match(p)) {
        return Err(WfError::msg(format!("invalid runs_dir: {raw}")));
    }
    Ok(parts.join("/"))
}

fn check_raw_token(raw: &str) -> Result<String> {
    let token = strip_outer_wrapper(raw);
    if token.is_empty() || token.contains('\\') || token.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(WfError::msg(format!("expected canonical repository-relative path: {raw}")));
    }
    if token.split('/').any(|s| s == "..") {
        return Err(WfError::msg(format!(
            "expected canonical repository-relative path (parent traversal '..' is not allowed): {raw}"
        )));
    }
    Ok(token)
}

/// Strip Windows `\\?\` extended-length verbatim prefixes so paths remain compatible
/// with external tools such as Git for Windows.
pub fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str() {
            if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
                return PathBuf::from(format!(r"\\{rest}"));
            }
            if let Some(rest) = s.strip_prefix(r"\\?\") {
                return PathBuf::from(rest);
            }
        }
    }
    path
}

/// Canonicalize a path and strip Windows `\\?\` verbatim prefixes.
pub fn canonicalize_path(path: impl AsRef<Path>) -> std::io::Result<PathBuf> {
    fs::canonicalize(path).map(strip_windows_verbatim)
}

pub fn normalize_repo_path(repo_root: &Path, raw: &str, opts: PathOpts) -> Result<ResolvedPath> {
    let token = check_raw_token(raw)?;
    let real_root = canonicalize_path(repo_root)
        .map_err(|e| WfError::msg(format!("invalid repo root {}: {e}", repo_root.display())))?;
    let mut rel = if Path::new(&token).is_absolute() {
        strip_absolute_root_prefix(&token, repo_root, &real_root)?
    } else {
        token
    };
    if opts.allow_line_anchor && !rel.is_empty() {
        rel = maybe_strip_anchors(&real_root, &rel, raw)?;
    }

    let segments: Vec<&str> = rel.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    if segments.contains(&"..") {
        return Err(WfError::msg(format!(
            "expected canonical repository-relative path (parent traversal '..' is not allowed): {raw}"
        )));
    }
    let canonical = if segments.is_empty() { ".".to_string() } else { segments.join("/") };
    if canonical == "." {
        if !opts.allow_dot {
            return Err(WfError::msg(format!("dot path is not allowed: {raw}")));
        }
        if opts.file {
            return Err(WfError::msg("expected file (got directory): ."));
        }
        return Ok(ResolvedPath { ref_path: canonical, abs: real_root });
    }
    walk_repo_segments(&real_root, &segments, &canonical, opts)
}

fn strip_absolute_root_prefix(token: &str, repo_root: &Path, real_root: &Path) -> Result<String> {
    let clean_real = real_root.to_string_lossy().trim_end_matches('/').to_string();
    let clean_raw = repo_root.to_string_lossy().trim_end_matches('/').to_string();
    for prefix in [&clean_raw, &clean_real] {
        if token == prefix {
            return Ok(String::new());
        }
        if let Some(rest) = token.strip_prefix(&format!("{prefix}/")) {
            return Ok(rest.trim_start_matches('/').to_string());
        }
    }
    // Resolve symlinks strictly above repo root (e.g. macOS /var -> /private/var)
    let parts: Vec<&str> = token.split('/').filter(|p| !p.is_empty()).collect();
    let mut prefix = String::new();
    for (idx, part) in parts.iter().enumerate() {
        prefix.push('/');
        prefix.push_str(part);
        let Ok(resolved) = canonicalize_path(&prefix) else {
            break;
        };
        if resolved.to_string_lossy().trim_end_matches('/') == clean_real {
            return Ok(parts[idx + 1..].join("/"));
        }
    }
    Err(WfError::msg(format!("path outside repository: {token}")))
}

fn maybe_strip_anchors(real_root: &Path, rel: &str, raw: &str) -> Result<String> {
    let direct_segs: Vec<&str> = rel.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    let mut direct_abs = real_root.to_path_buf();
    for s in &direct_segs {
        direct_abs.push(s);
    }
    if fs::symlink_metadata(&direct_abs).is_ok() {
        return Ok(rel.to_string());
    }
    let no_hash = hash_anchor_re().replace(rel, "").trim().to_string();
    let stripped = line_anchor_re().replace(&no_hash, "").trim().to_string();
    if stripped.is_empty() {
        return Err(WfError::msg(format!(
            "expected canonical repository-relative path (empty after stripping anchor): {raw}"
        )));
    }
    if stripped.split('/').any(|s| s == "..") {
        return Err(WfError::msg(format!(
            "expected canonical repository-relative path (parent traversal '..' is not allowed): {raw}"
        )));
    }
    Ok(stripped)
}

fn walk_repo_segments(real_root: &Path, segments: &[&str], canonical: &str, opts: PathOpts) -> Result<ResolvedPath> {
    let mut current = real_root.to_path_buf();
    let full_abs = segments.iter().fold(real_root.to_path_buf(), |mut p, s| {
        p.push(s);
        p
    });
    for seg in segments {
        current.push(seg);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(WfError::msg(format!("symlinked repository path: {canonical}")));
                }
            }
            Err(err) => {
                if !opts.exists
                    && matches!(err.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory)
                {
                    return Ok(ResolvedPath { ref_path: canonical.to_string(), abs: full_abs });
                }
                return Err(WfError::msg(format!("path not accessible ({canonical}): {err}")));
            }
        }
    }
    if opts.file {
        let meta = fs::metadata(&current).map_err(|e| WfError::msg(format!("cannot stat {canonical}: {e}")))?;
        if !meta.is_file() {
            let kind = if meta.is_dir() { "got directory" } else { "not a regular file" };
            return Err(WfError::msg(format!("expected file ({kind}): {canonical}")));
        }
    }
    Ok(ResolvedPath { ref_path: canonical.to_string(), abs: current })
}

pub fn canonical_ref(repo_root: &Path, raw: &str, opts: PathOpts) -> Result<ResolvedPath> {
    normalize_repo_path(repo_root, raw, opts)
}

pub fn resolve_ref(repo_root: &Path, raw: &str, opts: PathOpts) -> Result<PathBuf> {
    let mut o = opts;
    o.allow_line_anchor = false;
    Ok(normalize_repo_path(repo_root, raw, o)?.abs)
}

pub fn is_within_scope(ref_path: &str, scope: &str) -> bool {
    if scope == "." {
        return true;
    }
    let clean = scope.trim_end_matches('/');
    ref_path == clean || ref_path.starts_with(&format!("{clean}/"))
}

pub fn scopes_overlap(left: &str, right: &str) -> bool {
    is_within_scope(left, right) || is_within_scope(right, left)
}

pub fn same_file(a: &Path, b: &Path) -> bool {
    match (canonicalize_path(a), canonicalize_path(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}
