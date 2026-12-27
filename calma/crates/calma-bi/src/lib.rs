//! Calma BI & VCS domain engine (`calma-bi`, Calma Spec 01, Milestone M4).
//!
//! Pure domain logic with zero I/O:
//! - BI asset definitions and validation (`models`)
//! - RFC 8785 JCS canonicalization and SHA-256 content addressing (`canonical`)
//! - Stable-ID structural diff, newest-to-oldest field blame, and rollback planning (`diff_blame`)
//! - Candidate-tree reference integrity (`EC-7`) and `ReplacingMergeTree` warnings (`FR-11`) (`integrity`)

pub mod canonical;
pub mod compiler;
pub mod diff_blame;
pub mod error;
pub mod integrity;
pub mod lineage;
pub mod models;

pub use canonical::{canonicalize_asset, sha256_hex, to_jcs_string};
pub use compiler::{
    compile_chart_query, validate_asset_sql_at_commit, validate_chart_echarts_options,
    CompiledChartQuery, RuntimeFilterInput,
};
pub use diff_blame::{
    compute_field_blame, compute_structural_diff, plan_rollback_mutations, AssetDiffEntry,
    AssetTarget, BlameField, DiffChangeKind, FieldDiff, PlannedRollbackChange,
};
pub use error::BiError;
pub use integrity::{detect_replacing_merge_tree_warnings, validate_workspace_integrity};
pub use models::{
    AssetPayload, ChartDef, ChartType, ColumnContractDef, ContractColumnType, DashboardDef,
    DashboardFilterDef, DashboardLayoutItem, DatasetContractDef, DatasetDef, FilterOperator,
    FreshnessContractDef, MetricDef, NormalizedAsset, SortDirection, SortSpec, TimeGrain,
};
