//! Safe streaming `.tar.gz` and `.zip` `dbt` bundle extraction (`Spec 02 FR-2`, `EC-3`).

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Cursor, Read};
use std::path::{Component, Path, PathBuf};

use flate2::read::GzDecoder;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::error::DbtError;

/// Hard uncompressed extraction ceiling (`EC-3`: 250 MiB).
pub const MAX_BUNDLE_UNCOMPRESSED_BYTES: u64 = 262_144_000;

/// Hard file-entry ceiling (`EC-3`: 5,000 entries).
pub const MAX_BUNDLE_FILES: usize = 5_000;

/// Metadata returned after validating and extracting a `dbt` project bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedBundleInfo {
    pub bundle_hash: String,
    pub dbt_project_name: String,
    pub file_count: usize,
    pub stripped_profiles_yml: bool,
}

/// A validated bundle in a temporary folder next to its destination. Dropping
/// it removes that folder.
#[derive(Debug)]
pub struct StagedBundle {
    pub info: ExtractedBundleInfo,
    staging: tempfile::TempDir,
    project_root: PathBuf,
}

impl StagedBundle {
    /// Moves the project into place. The previous files move to the temporary
    /// folder and come back if the move fails.
    pub fn install(&self, dest_dir: &Path) -> Result<(), DbtError> {
        let previous = self.staging.path().join("previous");
        let replaces = dest_dir.exists();
        if replaces {
            fs::rename(dest_dir, &previous).map_err(|e| {
                DbtError::Upstream(format!("failed to stage previous bundle backup: {e}"))
            })?;
        }
        fs::rename(&self.project_root, dest_dir).map_err(|e| {
            if replaces {
                let _ = fs::rename(&previous, dest_dir);
            }
            DbtError::Upstream(format!("failed to commit extracted bundle dir: {e}"))
        })
    }
}

#[derive(Debug, Deserialize)]
struct DbtProjectYaml {
    name: Option<String>,
}

/// Parses and validates `dbt_project.yml` at `project_root`, returning its `name`.
pub(crate) fn parse_dbt_project_name(project_root: &Path) -> Result<String, DbtError> {
    let yml_path = project_root.join("dbt_project.yml");
    if !yml_path.is_file() {
        return Err(DbtError::Validation(
            "dbt_project.yml is missing at the project root".to_string(),
        ));
    }
    let raw = fs::read_to_string(&yml_path)
        .map_err(|e| DbtError::Validation(format!("failed to read dbt_project.yml: {e}")))?;
    let parsed: DbtProjectYaml = serde_norway::from_str(&raw)
        .map_err(|e| DbtError::Validation(format!("invalid dbt_project.yml: {e}")))?;
    let name = parsed
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            DbtError::Validation("dbt_project.yml must define a non-empty 'name'".to_string())
        })?;
    Ok(name.to_string())
}

fn sanitize_archive_rel_path(raw: &str) -> Result<Option<PathBuf>, DbtError> {
    if raw.contains('\\') {
        return Err(DbtError::Validation(format!(
            "archive path contains illegal backslash: {raw:?}"
        )));
    }
    let trimmed = raw.trim_start_matches("./");
    if trimmed.is_empty() || trimmed == "." {
        return Ok(None);
    }
    let mut clean = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(DbtError::Validation(format!(
                    "archive path escapes project root: {raw:?}"
                )));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Ok(None);
    }
    Ok(Some(clean))
}

fn is_profiles_yml(rel: &Path) -> bool {
    rel.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("profiles.yml"))
}

pub(crate) fn is_python_model_path(rel: &Path) -> bool {
    let mut comps = rel.components();
    let first_is_models = matches!(
        comps.next(),
        Some(Component::Normal(seg)) if seg.to_str().is_some_and(|s| s.eq_ignore_ascii_case("models"))
    );
    let is_py = rel
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("py"));
    first_is_models && is_py
}

fn copy_bounded<R: Read>(
    reader: R,
    out_path: &Path,
    total_bytes: &mut u64,
    max_bytes: u64,
) -> Result<(), DbtError> {
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| DbtError::Upstream(format!("failed to create directory: {e}")))?;
    }
    let remaining = max_bytes.saturating_sub(*total_bytes);
    let mut limited = reader.take(remaining.saturating_add(1));
    let mut file = File::create(out_path)
        .map_err(|e| DbtError::Upstream(format!("failed to write extracted file: {e}")))?;
    let mut buf = [0u8; 32 * 1024];
    let mut written: u64 = 0;
    loop {
        let n = limited
            .read(&mut buf)
            .map_err(|e| DbtError::Validation(format!("corrupt archive stream: {e}")))?;
        if n == 0 {
            break;
        }
        written = written.saturating_add(n as u64);
        if written > remaining {
            return Err(DbtError::ByteLimitExceeded(format!(
                "uncompressed bundle size exceeds ceiling of {max_bytes} bytes"
            )));
        }
        io::Write::write_all(&mut file, &buf[..n])
            .map_err(|e| DbtError::Upstream(format!("failed to write extracted file: {e}")))?;
    }
    *total_bytes = total_bytes.saturating_add(written);
    Ok(())
}

fn detect_is_zip(bytes: &[u8], hint: Option<&str>) -> Result<bool, DbtError> {
    if bytes.len() >= 4 && &bytes[..4] == b"PK\x03\x04" {
        return Ok(true);
    }
    if bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b {
        return Ok(false);
    }
    if let Some(name) = hint.map(|s| s.to_ascii_lowercase()) {
        if name.ends_with(".zip") {
            return Ok(true);
        }
        if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
            return Ok(false);
        }
    }
    Err(DbtError::Validation(
        "unsupported archive format: expected .tar.gz or .zip".to_string(),
    ))
}

fn resolve_project_root(stage_root: &Path) -> Result<PathBuf, DbtError> {
    if stage_root.join("dbt_project.yml").is_file() {
        return Ok(stage_root.to_path_buf());
    }
    let mut top_entries = Vec::new();
    for entry in fs::read_dir(stage_root)
        .map_err(|e| DbtError::Upstream(format!("failed to inspect staged bundle: {e}")))?
    {
        let entry = entry
            .map_err(|e| DbtError::Upstream(format!("failed to inspect staged bundle: {e}")))?;
        let name = entry.file_name();
        if name.to_str() == Some("__MACOSX") {
            continue;
        }
        top_entries.push(entry.path());
    }
    if top_entries.len() == 1
        && top_entries[0].is_dir()
        && top_entries[0].join("dbt_project.yml").is_file()
    {
        return Ok(top_entries.remove(0));
    }
    Err(DbtError::Validation(
        "dbt_project.yml is missing at the archive root".to_string(),
    ))
}

fn walk_and_hash_project(
    root: &Path,
    dir: &Path,
    hashes: &mut BTreeMap<String, String>,
    stripped_profiles: &mut bool,
) -> Result<(), DbtError> {
    for entry in fs::read_dir(dir)
        .map_err(|e| DbtError::Upstream(format!("failed to read extracted directory: {e}")))?
    {
        let entry = entry
            .map_err(|e| DbtError::Upstream(format!("failed to read extracted directory: {e}")))?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| DbtError::Upstream(format!("failed to stat extracted entry: {e}")))?;
        if meta.file_type().is_symlink() {
            return Err(DbtError::Validation(
                "symlinks are not permitted in dbt bundles".to_string(),
            ));
        }
        let rel = path
            .strip_prefix(root)
            .map_err(|e| DbtError::Upstream(format!("path strip error: {e}")))?;
        if meta.is_dir() {
            walk_and_hash_project(root, &path, hashes, stripped_profiles)?;
        } else if meta.is_file() {
            if is_profiles_yml(rel) {
                fs::remove_file(&path).map_err(|e| {
                    DbtError::Upstream(format!("failed to strip profiles.yml: {e}"))
                })?;
                *stripped_profiles = true;
                continue;
            }
            if is_python_model_path(rel) {
                return Err(DbtError::Validation(format!(
                    "Python dbt models are not permitted in Spec 02: {}",
                    rel.display()
                )));
            }
            let bytes = fs::read(&path)
                .map_err(|e| DbtError::Upstream(format!("failed to hash extracted file: {e}")))?;
            let digest = hex::encode(Sha256::digest(&bytes));
            let posix = rel
                .components()
                .filter_map(|c| match c {
                    Component::Normal(s) => s.to_str(),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("/");
            hashes.insert(posix, digest);
        }
    }
    Ok(())
}

/// Validates a `.tar.gz` or `.zip` `dbt` bundle and unpacks it next to
/// `dest_dir`, using the Spec 02 ceilings (`250 MiB` uncompressed, `5,000` entries).
pub fn stage_dbt_bundle(
    archive_bytes: &[u8],
    file_name_hint: Option<&str>,
    dest_dir: &Path,
) -> Result<StagedBundle, DbtError> {
    stage_dbt_bundle_with_limits(
        archive_bytes,
        file_name_hint,
        dest_dir,
        MAX_BUNDLE_UNCOMPRESSED_BYTES,
        MAX_BUNDLE_FILES,
    )
}

/// Same as [`stage_dbt_bundle`] with configurable ceilings (used by tests).
pub fn stage_dbt_bundle_with_limits(
    archive_bytes: &[u8],
    file_name_hint: Option<&str>,
    dest_dir: &Path,
    max_uncompressed_bytes: u64,
    max_files: usize,
) -> Result<StagedBundle, DbtError> {
    let is_zip = detect_is_zip(archive_bytes, file_name_hint)?;

    let parent = dest_dir.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|e| DbtError::Upstream(format!("failed to create bundle parent dir: {e}")))?;
    let staging = tempfile::Builder::new()
        .prefix(".calma-dbt-stage-")
        .tempdir_in(parent)
        .map_err(|e| DbtError::Upstream(format!("failed to create staging dir: {e}")))?;
    let unpacked = staging.path().join("new");
    fs::create_dir(&unpacked)
        .map_err(|e| DbtError::Upstream(format!("failed to create staging dir: {e}")))?;

    let mut total_bytes: u64 = 0;
    let mut file_count: usize = 0;
    let mut stripped_profiles_yml = false;

    if is_zip {
        let mut archive = zip::ZipArchive::new(Cursor::new(archive_bytes))
            .map_err(|e| DbtError::Validation(format!("invalid .zip archive: {e}")))?;
        for idx in 0..archive.len() {
            let entry = archive
                .by_index(idx)
                .map_err(|e| DbtError::Validation(format!("corrupt .zip entry: {e}")))?;
            if entry.is_symlink() {
                return Err(DbtError::Validation(
                    "symlinks are not permitted in dbt bundles".to_string(),
                ));
            }
            if let Some(mode) = entry.unix_mode() {
                if (mode & 0o170000) == 0o120000 {
                    return Err(DbtError::Validation(
                        "symlinks are not permitted in dbt bundles".to_string(),
                    ));
                }
            }
            let entry_name = entry
                .name()
                .map_err(|e| DbtError::Validation(format!("invalid .zip entry name: {e}")))?;
            let Some(rel) = sanitize_archive_rel_path(&entry_name)? else {
                continue;
            };
            file_count += 1;
            if file_count > max_files {
                return Err(DbtError::ByteLimitExceeded(format!(
                    "bundle entry count exceeds ceiling of {max_files} entries"
                )));
            }
            if entry.is_dir() {
                fs::create_dir_all(unpacked.join(&rel))
                    .map_err(|e| DbtError::Upstream(format!("failed to create dir: {e}")))?;
                continue;
            }
            if is_profiles_yml(&rel) {
                stripped_profiles_yml = true;
                continue;
            }
            let out_path = unpacked.join(&rel);
            copy_bounded(entry, &out_path, &mut total_bytes, max_uncompressed_bytes)?;
        }
    } else {
        let gz = GzDecoder::new(Cursor::new(archive_bytes));
        let mut archive = tar::Archive::new(gz);
        let entries = archive
            .entries()
            .map_err(|e| DbtError::Validation(format!("invalid .tar.gz archive: {e}")))?;
        for entry_res in entries {
            let entry = entry_res
                .map_err(|e| DbtError::Validation(format!("corrupt .tar.gz entry: {e}")))?;
            let entry_type = entry.header().entry_type();
            // `git archive` puts a PAX global header first; it carries no file.
            if entry_type.is_pax_global_extensions() {
                continue;
            }
            if !(entry_type.is_file() || entry_type.is_dir()) {
                return Err(DbtError::Validation(format!(
                    "unsupported tar entry type ({entry_type:?}) in dbt bundle"
                )));
            }
            let raw_path = entry
                .path()
                .map_err(|e| DbtError::Validation(format!("invalid tar entry path: {e}")))?;
            let raw_str = raw_path
                .to_str()
                .ok_or_else(|| DbtError::Validation("non-UTF-8 path in archive".to_string()))?;
            let Some(rel) = sanitize_archive_rel_path(raw_str)? else {
                continue;
            };
            file_count += 1;
            if file_count > max_files {
                return Err(DbtError::ByteLimitExceeded(format!(
                    "bundle entry count exceeds ceiling of {max_files} entries"
                )));
            }
            if entry_type.is_dir() {
                fs::create_dir_all(unpacked.join(&rel))
                    .map_err(|e| DbtError::Upstream(format!("failed to create dir: {e}")))?;
                continue;
            }
            if is_profiles_yml(&rel) {
                stripped_profiles_yml = true;
                continue;
            }
            let out_path = unpacked.join(&rel);
            copy_bounded(entry, &out_path, &mut total_bytes, max_uncompressed_bytes)?;
        }
    }

    let project_root = resolve_project_root(&unpacked)?;
    let dbt_project_name = parse_dbt_project_name(&project_root)?;

    let mut hashes = BTreeMap::new();
    walk_and_hash_project(
        &project_root,
        &project_root,
        &mut hashes,
        &mut stripped_profiles_yml,
    )?;

    let mut hasher = Sha256::new();
    for (rel_path, digest) in &hashes {
        hasher.update(rel_path.as_bytes());
        hasher.update(b":");
        hasher.update(digest.as_bytes());
        hasher.update(b"\n");
    }
    let bundle_hash = hex::encode(hasher.finalize());

    Ok(StagedBundle {
        info: ExtractedBundleInfo {
            bundle_hash,
            dbt_project_name,
            file_count: hashes.len(),
            stripped_profiles_yml,
        },
        staging,
        project_root,
    })
}
