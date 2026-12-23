//! `local_path` `dbt` project sandbox guard (`Spec 02 FR-2`, `AC-2`).

use std::fs;
use std::path::{Path, PathBuf};

use crate::bundle::{is_python_model_path, parse_dbt_project_name};
use crate::error::DbtError;

/// Validated canonical directory and project name for a `local_path` `dbt` project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedLocalProject {
    pub canonical_dir: PathBuf,
    pub dbt_project_name: String,
}

fn walk_and_validate_tree(project_root: &Path, dir: &Path) -> Result<(), DbtError> {
    for entry in fs::read_dir(dir)
        .map_err(|e| DbtError::Validation(format!("failed to inspect local_path dir: {e}")))?
    {
        let entry = entry
            .map_err(|e| DbtError::Validation(format!("failed to inspect local_path dir: {e}")))?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| DbtError::Validation(format!("failed to stat local_path entry: {e}")))?;

        if meta.file_type().is_symlink() {
            let resolved = fs::canonicalize(&path).map_err(|e| {
                DbtError::Validation(format!(
                    "broken symlink '{}' inside local_path project: {e}",
                    path.display()
                ))
            })?;
            if !resolved.starts_with(project_root) {
                return Err(DbtError::Validation(format!(
                    "symlink '{}' escapes local_path project directory",
                    path.display()
                )));
            }
            if resolved.is_dir() {
                return Err(DbtError::Validation(format!(
                    "directory symlink '{}' is not permitted inside local_path project",
                    path.display()
                )));
            }
        }

        let rel = path
            .strip_prefix(project_root)
            .map_err(|e| DbtError::Upstream(format!("path strip error: {e}")))?;
        if is_python_model_path(rel) {
            return Err(DbtError::Validation(format!(
                "Python dbt models are not permitted in Spec 02: {}",
                rel.display()
            )));
        }

        if meta.is_dir() {
            walk_and_validate_tree(project_root, &path)?;
        }
    }
    Ok(())
}

/// Validates that `raw_path` resolves strictly inside `projects_root`
/// (`CALMA_DBT_PROJECTS_ROOT`), contains no escaping symlinks or Python models,
/// and has a valid `dbt_project.yml`.
pub fn validate_local_project_dir(
    projects_root: Option<&Path>,
    raw_path: &str,
) -> Result<ValidatedLocalProject, DbtError> {
    let Some(root) = projects_root else {
        return Err(DbtError::Validation(
            "CALMA_DBT_PROJECTS_ROOT must be configured to use local_path dbt projects".to_string(),
        ));
    };
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err(DbtError::Validation(
            "localPath must not be empty".to_string(),
        ));
    }

    let canonical_root = fs::canonicalize(root).map_err(|e| {
        DbtError::Validation(format!(
            "CALMA_DBT_PROJECTS_ROOT '{}' is not accessible: {e}",
            root.display()
        ))
    })?;
    if !canonical_root.is_dir() {
        return Err(DbtError::Validation(
            "CALMA_DBT_PROJECTS_ROOT must be a directory".to_string(),
        ));
    }

    let requested = PathBuf::from(trimmed);
    let candidate = if requested.is_absolute() {
        requested
    } else {
        canonical_root.join(requested)
    };
    let canonical_dir = fs::canonicalize(&candidate).map_err(|e| {
        DbtError::Validation(format!("localPath '{}' does not exist: {e}", trimmed))
    })?;
    if !canonical_dir.is_dir() {
        return Err(DbtError::Validation(
            "localPath must point to an existing directory".to_string(),
        ));
    }
    if !canonical_dir.starts_with(&canonical_root) || canonical_dir == canonical_root {
        return Err(DbtError::Validation(
            "localPath must resolve to a strict subdirectory inside CALMA_DBT_PROJECTS_ROOT"
                .to_string(),
        ));
    }

    walk_and_validate_tree(&canonical_dir, &canonical_dir)?;
    let dbt_project_name = parse_dbt_project_name(&canonical_dir)?;

    Ok(ValidatedLocalProject {
        canonical_dir,
        dbt_project_name,
    })
}
