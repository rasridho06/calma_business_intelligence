//! Calma `dbt` artifact parser, safe bundle/local-path manager, and warehouse
//! Data Contract engine (`Spec 02`).

pub mod artifacts;
pub mod bundle;
pub mod contracts;
pub mod error;
pub mod local_path;
pub mod runner;
pub mod runtime;
pub mod worker;

pub use artifacts::{
    parse_manifest_json, parse_run_results_json, ParsedManifest, MAX_ARTIFACT_BYTES,
};
pub use bundle::{
    stage_dbt_bundle, stage_dbt_bundle_with_limits, ExtractedBundleInfo, StagedBundle,
    MAX_BUNDLE_FILES, MAX_BUNDLE_UNCOMPRESSED_BYTES,
};
pub use contracts::{
    build_dbt_model_relation_sql, evaluate_dbt_model_contract, evaluate_sql_contract,
    normalize_arrow_type_family, synthesize_dbt_model_contract,
};
pub use error::DbtError;
pub use local_path::{validate_local_project_dir, ValidatedLocalProject};
pub use runner::{
    check_packages_yml_policy, parse_dbt_profile_name, render_ephemeral_profiles_yml,
    run_dbt_subprocess, validate_dbt_selector, BoundedLogTail, CancelReason, SubprocessOutcome,
    SubprocessResult, SubprocessSpec, MAX_LOG_TAIL_BYTES, MAX_SELECTOR_LEN,
};
pub use runtime::{
    acquire_venv_lock, pinned_dbt_versions, probe_dbt_runtime, resolve_or_provision_runtime,
    runtime_cannot_be_provisioned, DbtRuntimeMode, DbtRuntimeStatus, PinnedDbtVersions,
    ResolvedDbtRuntime, VenvLockGuard,
};
pub use worker::{merge_discovered_tables, DbtWorker, DbtWorkerConfig};
