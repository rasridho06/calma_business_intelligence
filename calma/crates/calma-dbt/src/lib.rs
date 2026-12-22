//! Calma `dbt` artifact parser, safe bundle/local-path manager, and warehouse
//! Data Contract engine (`Spec 02`).

pub mod artifacts;
pub mod bundle;
pub mod error;
pub mod local_path;

pub use artifacts::{
    parse_manifest_json, parse_run_results_json, ParsedManifest, MAX_ARTIFACT_BYTES,
};
pub use bundle::{
    extract_dbt_bundle, extract_dbt_bundle_with_limits, ExtractedBundleInfo, MAX_BUNDLE_FILES,
    MAX_BUNDLE_UNCOMPRESSED_BYTES,
};
pub use error::DbtError;
pub use local_path::{validate_local_project_dir, ValidatedLocalProject};
