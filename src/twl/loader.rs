use crate::errors::{Issue, Result, Span, WfError};
use crate::paths::{PathOpts, canonical_ref, canonicalize_path, resolve_ref};
use crate::twl::ast::FileAst;
use crate::twl::parser::parse_source;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct LoadedModule {
    pub rel_path: String,
    pub ast: FileAst,
    pub import_targets: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct ModuleGraph {
    pub entry_rel: String,
    pub modules: BTreeMap<String, LoadedModule>,
}

pub fn load_module_graph(repo_root: &Path, entry_file: &Path) -> Result<ModuleGraph> {
    let (base_root, entry_rel) = resolve_entry_root(repo_root, entry_file)?;
    let mut modules = BTreeMap::new();
    let mut active = Vec::new();
    load_recursive(&base_root, &entry_rel, &mut active, &mut modules)?;
    Ok(ModuleGraph { entry_rel, modules })
}

fn resolve_entry_root(repo_root: &Path, entry_file: &Path) -> Result<(PathBuf, String)> {
    let raw_entry = entry_file.to_string_lossy().to_string();
    let in_repo_candidate = entry_rel_under_repo(repo_root, entry_file).unwrap_or_else(|| raw_entry.clone());
    match canonical_ref(repo_root, &in_repo_candidate, PathOpts::resolve().exists_file()) {
        Ok(resolved) => Ok((repo_root.to_path_buf(), resolved.ref_path)),
        Err(err) => {
            if !is_safe_external_entry(repo_root, entry_file, &raw_entry) {
                return Err(err);
            }
            let meta = fs::symlink_metadata(entry_file)
                .map_err(|e| WfError::msg(format!("cannot read TWL file {}: {e}", entry_file.display())))?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(WfError::msg(format!(
                    "TWL entry file must be a regular non-symlink file: {}",
                    entry_file.display()
                )));
            }
            let parent = entry_file.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
            let workflow_root = canonicalize_path(parent)
                .map_err(|e| WfError::msg(format!("cannot resolve workflow directory {}: {e}", parent.display())))?;
            let file_name = entry_file
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| WfError::msg(format!("invalid TWL file name: {}", entry_file.display())))?;
            let resolved = canonical_ref(&workflow_root, file_name, PathOpts::resolve().exists_file())?;
            Ok((workflow_root, resolved.ref_path))
        }
    }
}

fn entry_rel_under_repo(repo_root: &Path, entry_file: &Path) -> Option<String> {
    if entry_file.is_relative() {
        return relative_path_to_posix(entry_file);
    }
    if let Ok(rel) = entry_file.strip_prefix(repo_root) {
        return relative_path_to_posix(rel);
    }
    let real_root = canonicalize_path(repo_root).ok()?;
    if let Ok(rel) = entry_file.strip_prefix(&real_root) {
        return relative_path_to_posix(rel);
    }
    let mut prefix = PathBuf::new();
    let comps: Vec<_> = entry_file.components().collect();
    for (idx, comp) in comps.iter().enumerate() {
        prefix.push(comp);
        if let Ok(resolved) = canonicalize_path(&prefix)
            && resolved == real_root
        {
            let tail: PathBuf = comps[idx + 1..].iter().collect();
            return relative_path_to_posix(&tail);
        }
    }
    None
}

fn relative_path_to_posix(rel: &Path) -> Option<String> {
    use std::path::Component;
    let mut segs = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(os) => {
                let s = os.to_str()?;
                if s.is_empty() || s.contains('/') || s.contains('\\') || s.bytes().any(|b| b < 0x20 || b == 0x7f) {
                    return None;
                }
                segs.push(s);
            }
            _ => return None,
        }
    }
    if segs.is_empty() { None } else { Some(segs.join("/")) }
}

fn is_safe_external_entry(repo_root: &Path, entry_file: &Path, raw: &str) -> bool {
    use std::path::Component;
    let has_forbidden_backslash = cfg!(not(windows)) && raw.contains('\\');
    if !entry_file.is_absolute()
        || has_forbidden_backslash
        || raw.bytes().any(|b| b < 0x20 || b == 0x7f)
        || entry_file.components().any(|c| matches!(c, Component::ParentDir))
    {
        return false;
    }
    if entry_file.starts_with(repo_root) {
        return false;
    }
    let Ok(real_root) = canonicalize_path(repo_root) else {
        return false;
    };
    if entry_file.starts_with(&real_root) {
        return false;
    }
    let mut prefix = PathBuf::new();
    for comp in entry_file.components() {
        prefix.push(comp);
        if let Ok(resolved) = canonicalize_path(&prefix)
            && resolved == real_root
        {
            return false;
        }
    }
    true
}

fn load_recursive(
    repo_root: &Path,
    rel_path: &str,
    active: &mut Vec<String>,
    modules: &mut BTreeMap<String, LoadedModule>,
) -> Result<()> {
    if modules.contains_key(rel_path) {
        return Ok(());
    }
    active.push(rel_path.to_string());
    let abs = resolve_ref(repo_root, rel_path, PathOpts::resolve().exists_file())?;
    let src = fs::read_to_string(&abs).map_err(|e| WfError::msg(format!("cannot read TWL file {rel_path}: {e}")))?;
    let ast = parse_source(rel_path, &src)?;
    let mut import_targets = BTreeMap::new();
    let mut seen_aliases = BTreeSet::new();
    for imp in &ast.imports {
        if !seen_aliases.insert(imp.alias.clone()) {
            return Err(span_err(
                "duplicate-import",
                &imp.alias,
                format!("duplicate import alias '{}'", imp.alias),
                &imp.span,
            ));
        }
        let target_rel = resolve_import_path(repo_root, rel_path, &imp.path, &imp.span)?;
        if active.iter().any(|p| p == &target_rel) {
            return Err(span_err(
                "cyclic-import",
                &imp.path,
                format!("cyclic import detected: {rel_path} -> {target_rel}"),
                &imp.span,
            ));
        }
        import_targets.insert(imp.alias.clone(), target_rel.clone());
        load_recursive(repo_root, &target_rel, active, modules)?;
    }
    active.pop();
    modules.insert(rel_path.to_string(), LoadedModule { rel_path: rel_path.to_string(), ast, import_targets });
    Ok(())
}

fn resolve_import_path(repo_root: &Path, importer_rel: &str, raw_import: &str, span: &Span) -> Result<String> {
    if is_unsafe_import_token(raw_import) {
        return Err(span_err(
            "unsafe-import-path",
            raw_import,
            format!(
                "import path must be repository-relative without '/', ':', '\\', control chars, or '..': {raw_import}"
            ),
            span,
        ));
    }
    let combined = if let Some(rest) = raw_import.strip_prefix("./") {
        let parent = Path::new(importer_rel).parent().and_then(|p| p.to_str()).unwrap_or("");
        if parent.is_empty() || parent == "." { rest.to_string() } else { format!("{parent}/{rest}") }
    } else {
        raw_import.to_string()
    };
    let resolved = canonical_ref(repo_root, &combined, PathOpts::resolve().exists_file()).map_err(|e| {
        span_err(
            "unsafe-import-path",
            raw_import,
            format!("failed to resolve import '{raw_import}': {}", e.message),
            span,
        )
    })?;
    Ok(resolved.ref_path)
}

fn is_unsafe_import_token(raw: &str) -> bool {
    let stripped = crate::paths::strip_outer_wrapper(raw);
    if raw != stripped
        || stripped.is_empty()
        || stripped.starts_with('/')
        || stripped.contains(':')
        || stripped.contains('\\')
        || stripped.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return true;
    }
    stripped.split('/').any(|seg| seg == "..")
}

fn span_err(code: &str, field: &str, detail: String, span: &Span) -> WfError {
    WfError::validation(
        format!("TWL compile error at {span}: {detail}"),
        vec![Issue::with_span(code, field, detail, span.clone())],
    )
}
