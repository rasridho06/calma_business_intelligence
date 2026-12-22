//! Spec 01 BI asset definitions (`DatasetDef`, `MetricDef`, `ChartDef`, `DashboardDef`).

use calma_store::AssetKind;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::BiError;

/// Supported time truncation grains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TimeGrain {
    Hour,
    Day,
    Week,
    Month,
    Quarter,
    Year,
}

/// Supported chart visualization kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChartType {
    Bar,
    Line,
    Area,
    Pie,
    Scatter,
    Table,
    Kpi,
}

/// Supported dashboard filter operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FilterOperator {
    Eq,
    In,
    Gte,
    Lte,
    Between,
}

/// Sort direction for chart results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortDirection {
    Asc,
    Desc,
}

/// One column sort specification on a chart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SortSpec {
    pub column: String,
    pub direction: SortDirection,
}

/// Canonical column type families supported by Data Contracts (`Spec 02 FR-12`, `FR-13`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContractColumnType {
    Boolean,
    Int64,
    Float64,
    Decimal,
    String,
    Date,
    Timestamp,
    Uuid,
    Json,
}

impl ContractColumnType {
    pub fn as_str(&self) -> &'static str {
        match self {
            ContractColumnType::Boolean => "boolean",
            ContractColumnType::Int64 => "int64",
            ContractColumnType::Float64 => "float64",
            ContractColumnType::Decimal => "decimal",
            ContractColumnType::String => "string",
            ContractColumnType::Date => "date",
            ContractColumnType::Timestamp => "timestamp",
            ContractColumnType::Uuid => "uuid",
            ContractColumnType::Json => "json",
        }
    }
}

/// Column-level contract rule keyed stably by `name` (`Spec 02 FR-12`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnContractDef {
    pub name: String,
    pub expected_type: ContractColumnType,
    pub nullable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unique: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_values: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Freshness SLA attached to a dataset contract (`Spec 02 FR-12`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FreshnessContractDef {
    pub timestamp_column: String,
    pub max_age_seconds: u64,
}

/// Optional VCS-tracked Data Contract embedded on `DatasetDef` (`Spec 02 FR-12`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatasetContractDef {
    pub columns: Vec<ColumnContractDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freshness: Option<FreshnessContractDef>,
}

/// Virtual dataset definition backed by a single connector SQL query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatasetDef {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub connector_id: String,
    pub sql: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract: Option<DatasetContractDef>,
}

/// Reusable metric definition scoped to a dataset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricDef {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub dataset_id: String,
    pub expression: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_time_grain: Option<TimeGrain>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter_sql: Option<String>,
}

/// Chart definition referencing a dataset and metrics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChartDef {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub dataset_id: String,
    pub chart_type: ChartType,
    pub metric_ids: Vec<String>,
    pub dimension_columns: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_column: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_grain: Option<TimeGrain>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<Vec<SortSpec>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub echarts_options: Option<Map<String, Value>>,
}

/// Dashboard grid widget placement keyed stably by `chart_id` (`FR-17`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardLayoutItem {
    pub chart_id: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Dashboard filter definition keyed stably by `id` (`FR-17`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardFilterDef {
    pub id: String,
    pub column: String,
    pub operator: FilterOperator,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<Value>,
}

/// Dashboard definition containing layout items and filter definitions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardDef {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub layout: Vec<DashboardLayoutItem>,
    pub filters: Vec<DashboardFilterDef>,
}

/// Tagged wrapper over the four VCS-tracked BI asset definitions.
#[derive(Debug, Clone, PartialEq)]
pub enum AssetPayload {
    Dataset(DatasetDef),
    Metric(MetricDef),
    Chart(ChartDef),
    Dashboard(DashboardDef),
}

/// Validated and canonically ordered asset payload ready for JCS serialization.
#[derive(Debug, Clone, PartialEq)]
pub struct NormalizedAsset {
    pub payload: AssetPayload,
    pub json_value: Value,
}

impl AssetPayload {
    /// Returns the asset's kind tag.
    pub fn asset_kind(&self) -> AssetKind {
        match self {
            AssetPayload::Dataset(_) => AssetKind::Dataset,
            AssetPayload::Metric(_) => AssetKind::Metric,
            AssetPayload::Chart(_) => AssetKind::Chart,
            AssetPayload::Dashboard(_) => AssetKind::Dashboard,
        }
    }

    /// Returns the display name (`name` or dashboard `title`) stored in HEAD materialization.
    pub fn head_name(&self) -> &str {
        match self {
            AssetPayload::Dataset(d) => &d.name,
            AssetPayload::Metric(m) => &m.name,
            AssetPayload::Chart(c) => &c.name,
            AssetPayload::Dashboard(d) => &d.title,
        }
    }

    /// Returns the backing `connector_id` for datasets, or `None` for other asset kinds.
    pub fn connector_id(&self) -> Option<&str> {
        match self {
            AssetPayload::Dataset(d) => Some(&d.connector_id),
            AssetPayload::Metric(_) | AssetPayload::Chart(_) | AssetPayload::Dashboard(_) => None,
        }
    }

    /// Parses a raw JSON payload into the typed variant matching `asset_type`.
    pub fn from_raw(asset_type: AssetKind, raw: &Value) -> Result<Self, BiError> {
        let map_err = |e: serde_json::Error| {
            BiError::Validation(format!("invalid {} payload: {e}", asset_type.as_str()))
        };
        match asset_type {
            AssetKind::Dataset => serde_json::from_value(raw.clone())
                .map(AssetPayload::Dataset)
                .map_err(map_err),
            AssetKind::Metric => serde_json::from_value(raw.clone())
                .map(AssetPayload::Metric)
                .map_err(map_err),
            AssetKind::Chart => serde_json::from_value(raw.clone())
                .map(AssetPayload::Chart)
                .map_err(map_err),
            AssetKind::Dashboard => serde_json::from_value(raw.clone())
                .map(AssetPayload::Dashboard)
                .map_err(map_err),
        }
    }

    /// Validates required fields, identifier bounds, and duplicate stable IDs,
    /// returning the normalized payload with sorted `layout` and `filters`.
    pub fn validate_and_normalize(&self) -> Result<NormalizedAsset, BiError> {
        use std::collections::HashSet;

        use crate::canonical::cmp_utf16;

        fn req(field: &str, value: &str) -> Result<String, BiError> {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Err(BiError::Validation(format!("{field} must not be empty")));
            }
            Ok(trimmed.to_string())
        }

        fn opt(value: &Option<String>) -> Option<String> {
            value
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        }

        let payload = match self {
            AssetPayload::Dataset(d) => {
                let contract = d
                    .contract
                    .as_ref()
                    .map(|c| {
                        if c.columns.is_empty() {
                            return Err(BiError::Validation(
                                "contract.columns must not be empty".into(),
                            ));
                        }
                        let mut seen_cols = HashSet::new();
                        let mut columns = Vec::with_capacity(c.columns.len());
                        for col in &c.columns {
                            let name = req("contract.columns[].name", &col.name)?;
                            let lowered = name.to_ascii_lowercase();
                            if !seen_cols.insert(lowered) {
                                return Err(BiError::Validation(format!(
                                    "duplicate contract column '{name}'"
                                )));
                            }
                            let accepted_values = col
                                .accepted_values
                                .as_ref()
                                .map(|vals| {
                                    if vals.is_empty() {
                                        return Err(BiError::Validation(format!(
                                            "contract.columns['{name}'].acceptedValues must not be empty"
                                        )));
                                    }
                                    vals.iter()
                                        .map(|v| {
                                            req(
                                                "contract.columns[].acceptedValues[]",
                                                v,
                                            )
                                        })
                                        .collect::<Result<Vec<_>, BiError>>()
                                })
                                .transpose()?;
                            columns.push(ColumnContractDef {
                                name,
                                expected_type: col.expected_type,
                                nullable: col.nullable,
                                unique: col.unique,
                                accepted_values,
                                description: opt(&col.description),
                            });
                        }
                        columns.sort_by(|a, b| cmp_utf16(&a.name, &b.name));

                        let freshness = c
                            .freshness
                            .as_ref()
                            .map(|f| {
                                if f.max_age_seconds == 0 {
                                    return Err(BiError::Validation(
                                        "contract.freshness.maxAgeSeconds must be > 0".into(),
                                    ));
                                }
                                Ok(FreshnessContractDef {
                                    timestamp_column: req(
                                        "contract.freshness.timestampColumn",
                                        &f.timestamp_column,
                                    )?,
                                    max_age_seconds: f.max_age_seconds,
                                })
                            })
                            .transpose()?;

                        Ok(DatasetContractDef { columns, freshness })
                    })
                    .transpose()?;

                AssetPayload::Dataset(DatasetDef {
                    name: req("name", &d.name)?,
                    description: opt(&d.description),
                    connector_id: req("connectorId", &d.connector_id)?,
                    sql: req("sql", &d.sql)?,
                    contract,
                })
            }
            AssetPayload::Metric(m) => AssetPayload::Metric(MetricDef {
                name: req("name", &m.name)?,
                description: opt(&m.description),
                dataset_id: req("datasetId", &m.dataset_id)?,
                expression: req("expression", &m.expression)?,
                default_time_grain: m.default_time_grain,
                filter_sql: opt(&m.filter_sql),
            }),
            AssetPayload::Chart(c) => {
                if let Some(limit) = c.limit {
                    if limit == 0 || limit > 50_000 {
                        return Err(BiError::Validation(
                            "chart limit must be between 1 and 50000".into(),
                        ));
                    }
                }
                let metric_ids = c
                    .metric_ids
                    .iter()
                    .map(|id| req("metricIds[]", id))
                    .collect::<Result<Vec<_>, _>>()?;
                let dimension_columns = c
                    .dimension_columns
                    .iter()
                    .map(|col| req("dimensionColumns[]", col))
                    .collect::<Result<Vec<_>, _>>()?;
                let sort = c
                    .sort
                    .as_ref()
                    .map(|items| {
                        items
                            .iter()
                            .map(|s| {
                                Ok(SortSpec {
                                    column: req("sort[].column", &s.column)?,
                                    direction: s.direction,
                                })
                            })
                            .collect::<Result<Vec<_>, BiError>>()
                    })
                    .transpose()?;

                AssetPayload::Chart(ChartDef {
                    name: req("name", &c.name)?,
                    description: opt(&c.description),
                    dataset_id: req("datasetId", &c.dataset_id)?,
                    chart_type: c.chart_type,
                    metric_ids,
                    dimension_columns,
                    time_column: opt(&c.time_column),
                    time_grain: c.time_grain,
                    limit: c.limit,
                    sort,
                    echarts_options: c.echarts_options.clone(),
                })
            }
            AssetPayload::Dashboard(d) => {
                let mut seen_charts = HashSet::new();
                let mut layout = Vec::with_capacity(d.layout.len());
                for item in &d.layout {
                    let chart_id = req("layout[].chartId", &item.chart_id)?;
                    if item.x < 0 || item.y < 0 || item.w < 1 || item.h < 1 {
                        return Err(BiError::Validation(format!(
                            "layout item for chart '{chart_id}' has invalid bounds"
                        )));
                    }
                    if !seen_charts.insert(chart_id.clone()) {
                        return Err(BiError::Validation(format!(
                            "duplicate layout chartId '{chart_id}'"
                        )));
                    }
                    layout.push(DashboardLayoutItem {
                        chart_id,
                        x: item.x,
                        y: item.y,
                        w: item.w,
                        h: item.h,
                    });
                }
                layout.sort_by(|a, b| cmp_utf16(&a.chart_id, &b.chart_id));

                let mut seen_filters = HashSet::new();
                let mut filters = Vec::with_capacity(d.filters.len());
                for f in &d.filters {
                    let id = req("filters[].id", &f.id)?;
                    let column = req("filters[].column", &f.column)?;
                    if !seen_filters.insert(id.clone()) {
                        return Err(BiError::Validation(format!("duplicate filter id '{id}'")));
                    }
                    filters.push(DashboardFilterDef {
                        id,
                        column,
                        operator: f.operator,
                        default_value: f.default_value.clone(),
                    });
                }
                filters.sort_by(|a, b| cmp_utf16(&a.id, &b.id));

                AssetPayload::Dashboard(DashboardDef {
                    title: req("title", &d.title)?,
                    description: opt(&d.description),
                    layout,
                    filters,
                })
            }
        };

        let json_value = match &payload {
            AssetPayload::Dataset(d) => serde_json::to_value(d),
            AssetPayload::Metric(m) => serde_json::to_value(m),
            AssetPayload::Chart(c) => serde_json::to_value(c),
            AssetPayload::Dashboard(d) => serde_json::to_value(d),
        }
        .map_err(|e| BiError::Validation(format!("failed to serialize asset payload: {e}")))?;

        Ok(NormalizedAsset {
            payload,
            json_value,
        })
    }
}
