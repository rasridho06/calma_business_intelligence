//! The table and asset map and its impact analysis (`Spec 02 FR-10`, `FR-14`,
//! `FR-18`). Everything is calculated from stored metadata; nothing is saved.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use calma_connector::{guard, SqlDialect};
use calma_store::{
    ConnectorRecord, ContractCheckRunRecord, ContractTargetType, DbtNodeRecord, DbtProjectRecord,
    DbtResourceType, DiscoveredTable, Schedule, SyncPipeline,
};
use serde::Serialize;

use crate::models::AssetPayload;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LineageNodeKind {
    SourceTable,
    SyncPipeline,
    WarehouseTable,
    DbtSource,
    DbtModel,
    DbtTest,
    Dataset,
    Metric,
    Chart,
    Dashboard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LineageEdgeKind {
    SyncsTo,
    BindsTable,
    DbtDependsOn,
    Queries,
    Aggregates,
    Visualizes,
    Embeds,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContractStatus {
    Passed,
    Violated,
    Unchecked,
    None,
}

/// A schedule that runs the pipeline or project of a node (`FR-18`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LineageSchedule {
    pub id: String,
    pub name: String,
    pub paused: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LineageNode {
    pub id: String,
    pub kind: LineageNodeKind,
    pub name: String,
    pub qualified_name: String,
    pub connector_id: Option<String>,
    pub dbt_project_id: Option<String>,
    /// `false` for a table or dbt model that the catalog does not contain.
    pub materialized_in_warehouse: bool,
    pub is_published: bool,
    pub contract_status: ContractStatus,
    /// Column lineage is milestone M3c.
    pub column_lineage_status: &'static str,
    pub schedules: Vec<LineageSchedule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LineageEdge {
    pub id: String,
    pub source_node_id: String,
    pub target_node_id: String,
    pub edge_kind: LineageEdgeKind,
    pub confidence: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Upstream,
    Downstream,
}

/// A dbt node, and whether it declares types, constraints, or tests.
pub struct DbtLineageNode {
    pub node: DbtNodeRecord,
    pub has_contract: bool,
}

/// One asset of `HEAD` or of a pinned commit.
pub struct LineageAsset {
    pub id: String,
    pub payload: AssetPayload,
    pub is_published: bool,
    /// Checks before this time belong to an older definition. `None` for pinned assets.
    pub updated_at: Option<String>,
}

/// The stored metadata without the BI assets.
pub struct LineageSources {
    pub connectors: Vec<ConnectorRecord>,
    pub tables: Vec<DiscoveredTable>,
    pub pipelines: Vec<SyncPipeline>,
    pub projects: Vec<(DbtProjectRecord, Vec<DbtLineageNode>)>,
    pub schedules: Vec<Schedule>,
    pub checks: Vec<ContractCheckRunRecord>,
}

#[derive(Debug, Clone, Default)]
pub struct LineageGraph {
    nodes: BTreeMap<String, LineageNode>,
    edges: BTreeMap<(String, String), LineageEdge>,
}

/// Builds graphs from the metadata, with indexes for the lookups.
pub struct LineageBuilder<'a> {
    sources: &'a LineageSources,
    connectors: HashMap<&'a str, &'a ConnectorRecord>,
    /// Lower-case table name → tables.
    by_name: HashMap<(&'a str, String), Vec<&'a DiscoveredTable>>,
    checks: HashMap<(&'static str, &'a str), &'a ContractCheckRunRecord>,
}

impl<'a> LineageBuilder<'a> {
    pub fn new(sources: &'a LineageSources) -> Self {
        let mut by_name: HashMap<_, Vec<_>> = HashMap::new();
        for table in &sources.tables {
            by_name
                .entry((table.connector_id.as_str(), table.name.to_ascii_lowercase()))
                .or_default()
                .push(table);
        }
        Self {
            sources,
            connectors: sources
                .connectors
                .iter()
                .map(|c| (c.id.as_str(), c))
                .collect(),
            by_name,
            checks: sources
                .checks
                .iter()
                .map(|c| ((c.target_type.as_str(), c.target_id.as_str()), c))
                .collect(),
        }
    }

    /// Pipelines, dbt projects, and their tables.
    pub fn processes(&self) -> LineageGraph {
        use LineageEdgeKind::*;
        use LineageNodeKind::*;
        let mut graph = LineageGraph::default();

        for p in &self.sources.pipelines {
            let source = self.table(
                &mut graph,
                &p.source_connector_id,
                Some(&p.source_schema),
                &p.source_table,
                SourceTable,
            );
            let target = self.table(
                &mut graph,
                &p.target_connector_id,
                Some(&p.target_database),
                &p.target_table,
                WarehouseTable,
            );
            let id = format!("sync_pipeline:{}", p.id);
            let mut node = new_node(&id, SyncPipeline, &p.name);
            node.schedules = self.schedules(|s| s.targets.sync_pipeline_ids.contains(&p.id));
            graph.add(node);
            graph.link(&source, &id, SyncsTo);
            graph.link(&id, &target, SyncsTo);
        }

        for (project, nodes) in &self.sources.projects {
            let schedules = self.schedules(|s| {
                s.targets
                    .dbt
                    .as_ref()
                    .is_some_and(|dbt| dbt.project_id == project.id)
            });
            let mut ids = HashMap::new();
            for DbtLineageNode { node, has_contract } in nodes {
                let kind = match node.resource_type {
                    DbtResourceType::Source => DbtSource,
                    DbtResourceType::Test => DbtTest,
                    DbtResourceType::Model | DbtResourceType::Seed | DbtResourceType::Snapshot => {
                        DbtModel
                    }
                };
                let prefix = match kind {
                    DbtSource => "dbt_source",
                    DbtTest => "dbt_test",
                    _ => "dbt_model",
                };
                let id = format!("{prefix}:{}:{}", project.id, node.unique_id);
                ids.insert(node.unique_id.as_str(), id.clone());
                let mut item = new_node(&id, kind, &node.name);
                item.qualified_name = node.unique_id.clone();
                item.connector_id = Some(project.target_connector_id.clone());
                item.dbt_project_id = Some(project.id.clone());
                if kind == DbtModel {
                    item.schedules = schedules.clone();
                    let target = format!("{}:{}", project.id, node.unique_id);
                    item.contract_status = self.contract_status(
                        ContractTargetType::DbtModel,
                        &target,
                        *has_contract || node.contract_enforced,
                        Some(&node.updated_at),
                    );
                }
                // Tests and ephemeral models have no table.
                if kind != DbtTest && node.materialization.as_deref() != Some("ephemeral") {
                    let table = self.table(
                        &mut graph,
                        &project.target_connector_id,
                        Some(&node.schema_name),
                        &node.relation_name,
                        WarehouseTable,
                    );
                    item.materialized_in_warehouse = graph.nodes[&table].materialized_in_warehouse;
                    graph.add(item);
                    if kind == DbtSource {
                        graph.link(&table, &id, BindsTable);
                    } else {
                        graph.link(&id, &table, BindsTable);
                    }
                } else {
                    graph.add(item);
                }
            }
            for DbtLineageNode { node, .. } in nodes {
                for parent in &node.depends_on {
                    if let Some(parent) = ids.get(parent.as_str()) {
                        graph.link(parent, &ids[node.unique_id.as_str()], DbtDependsOn);
                    }
                }
            }
        }
        graph
    }

    /// Adds BI assets. Returns the datasets whose SQL could not be read.
    pub fn add_assets(&self, graph: &mut LineageGraph, assets: &[LineageAsset]) -> Vec<String> {
        use LineageEdgeKind::*;
        use LineageNodeKind::*;
        let mut unreadable = Vec::new();
        for asset in assets {
            let (id, name) = (asset_id(asset), asset.payload.head_name());
            match &asset.payload {
                AssetPayload::Dataset(dataset) => {
                    let mut node = new_node(&id, Dataset, name);
                    node.connector_id = Some(dataset.connector_id.clone());
                    node.contract_status = self.contract_status(
                        ContractTargetType::Dataset,
                        &asset.id,
                        dataset.contract.is_some(),
                        asset.updated_at.as_deref(),
                    );
                    graph.add(node);
                    // As admin, the guard also accepts tables that it does not know.
                    let plan = self
                        .connectors
                        .get(dataset.connector_id.as_str())
                        .and_then(|c| SqlDialect::from_connector_type(&c.connector_type).ok())
                        .and_then(|dialect| guard(&dataset.sql, dialect, &[], true).ok());
                    let Some(plan) = plan else {
                        unreadable.push(asset.id.clone());
                        continue;
                    };
                    for (schema, table) in &plan.referenced_tables {
                        let table = self.table(
                            graph,
                            &dataset.connector_id,
                            schema.as_deref(),
                            table,
                            SourceTable,
                        );
                        graph.link(&table, &id, Queries);
                    }
                }
                AssetPayload::Metric(metric) => {
                    graph.add(new_node(&id, Metric, name));
                    graph.link(&format!("dataset:{}", metric.dataset_id), &id, Aggregates);
                }
                AssetPayload::Chart(chart) => {
                    graph.add(new_node(&id, Chart, name));
                    graph.link(&format!("dataset:{}", chart.dataset_id), &id, Visualizes);
                    for metric in &chart.metric_ids {
                        graph.link(&format!("metric:{metric}"), &id, Visualizes);
                    }
                }
                AssetPayload::Dashboard(dashboard) => {
                    let mut node = new_node(&id, Dashboard, name);
                    node.is_published = asset.is_published;
                    graph.add(node);
                    for item in &dashboard.layout {
                        graph.link(&format!("chart:{}", item.chart_id), &id, Embeds);
                    }
                }
            }
        }
        unreadable
    }

    fn schedules(&self, runs: impl Fn(&Schedule) -> bool) -> Vec<LineageSchedule> {
        self.sources
            .schedules
            .iter()
            .filter(|s| runs(s))
            .map(|s| LineageSchedule {
                id: s.id.clone(),
                name: s.name.clone(),
                paused: s.paused,
            })
            .collect()
    }

    fn contract_status(
        &self,
        target_type: ContractTargetType,
        target_id: &str,
        has_contract: bool,
        updated_at: Option<&str>,
    ) -> ContractStatus {
        if !has_contract {
            return ContractStatus::None;
        }
        match self.checks.get(&(target_type.as_str(), target_id)) {
            Some(check) if updated_at.is_none_or(|at| check.checked_at.as_str() >= at) => {
                if check.passed {
                    ContractStatus::Passed
                } else {
                    ContractStatus::Violated
                }
            }
            _ => ContractStatus::Unchecked,
        }
    }

    /// Adds a table and returns its node ID. A table that a process writes or dbt
    /// reads is a `warehouse_table`; the ID does not depend on that.
    fn table(
        &self,
        graph: &mut LineageGraph,
        connector_id: &str,
        schema: Option<&str>,
        name: &str,
        kind: LineageNodeKind,
    ) -> String {
        let connector = self.connectors.get(connector_id);
        let default_schema = connector.map_or("", |c| match c.connector_type.as_str() {
            "postgres" => c.schema_name.as_deref().unwrap_or("public"),
            "clickhouse" => c.database_name.as_deref().unwrap_or("default"),
            _ => "",
        });
        let wanted = schema.unwrap_or(default_schema);
        let candidates = self
            .by_name
            .get(&(connector_id, name.to_ascii_lowercase()))
            .map_or(&[][..], Vec::as_slice);
        // The exact name first, because ClickHouse and quoted names are case-sensitive.
        let found = candidates
            .iter()
            .filter(|t| t.schema_name.eq_ignore_ascii_case(wanted))
            .max_by_key(|t| t.schema_name == wanted && t.name == name)
            .or(candidates.first().filter(|_| schema.is_none()));
        let (schema, name) = found.map_or((wanted, name), |t| (&t.schema_name, &t.name));

        let id = format!("table:{connector_id}:{schema}.{name}");
        let mut node = new_node(&id, kind, name);
        node.qualified_name = format!(
            "{}.{schema}.{name}",
            connector.map_or(connector_id, |c| c.name.as_str())
        );
        node.connector_id = Some(connector_id.to_string());
        node.materialized_in_warehouse = found.is_some();
        if kind == LineageNodeKind::WarehouseTable || !graph.nodes.contains_key(&id) {
            graph.add(node);
        }
        id
    }
}

fn new_node(id: &str, kind: LineageNodeKind, name: &str) -> LineageNode {
    LineageNode {
        id: id.to_string(),
        kind,
        name: name.to_string(),
        qualified_name: name.to_string(),
        connector_id: None,
        dbt_project_id: None,
        materialized_in_warehouse: true,
        is_published: false,
        contract_status: ContractStatus::None,
        column_lineage_status: "not_applicable",
        schedules: Vec::new(),
    }
}

fn asset_id(asset: &LineageAsset) -> String {
    format!("{}:{}", asset.payload.asset_kind().as_str(), asset.id)
}

impl LineageGraph {
    fn add(&mut self, node: LineageNode) {
        self.nodes.insert(node.id.clone(), node);
    }

    fn link(&mut self, source: &str, target: &str, edge_kind: LineageEdgeKind) {
        self.edges.insert(
            (source.to_string(), target.to_string()),
            LineageEdge {
                id: format!("{source}->{target}"),
                source_node_id: source.to_string(),
                target_node_id: target.to_string(),
                edge_kind,
                confidence: "verified",
            },
        );
    }

    pub fn contains(&self, id: &str) -> bool {
        self.nodes.contains_key(id)
    }

    pub fn into_parts(self) -> (Vec<LineageNode>, Vec<LineageEdge>) {
        let nodes = self.nodes;
        let edges = self
            .edges
            .into_values()
            .filter(|e| {
                nodes.contains_key(&e.source_node_id) && nodes.contains_key(&e.target_node_id)
            })
            .collect();
        (nodes.into_values().collect(), edges)
    }

    /// Distance of every node within `max_depth`, without the origin, and whether
    /// the limit cut something off. Visits each node once, so cycles end (`EC-2`).
    fn reach(
        &self,
        origin: &str,
        direction: Direction,
        max_depth: usize,
    ) -> (BTreeMap<&str, usize>, bool) {
        let mut next: HashMap<&str, Vec<&str>> = HashMap::new();
        for (source, target) in self.edges.keys() {
            let (from, to) = match direction {
                Direction::Downstream => (source, target),
                Direction::Upstream => (target, source),
            };
            if self.contains(from) && self.contains(to) {
                next.entry(from).or_default().push(to);
            }
        }
        let mut distances = BTreeMap::new();
        let mut truncated = false;
        let mut queue = VecDeque::from([(origin, 0)]);
        while let Some((node, distance)) = queue.pop_front() {
            for &to in next.get(node).into_iter().flatten() {
                if to == origin || distances.contains_key(to) {
                    continue;
                }
                if distance == max_depth {
                    truncated = true;
                    continue;
                }
                distances.insert(to, distance + 1);
                queue.push_back((to, distance + 1));
            }
        }
        (distances, truncated)
    }

    /// Keeps `origin` and what it reaches in the given directions.
    pub fn focus(&mut self, origin: &str, directions: &[Direction], max_depth: usize) {
        let mut keep: HashSet<String> = HashSet::from([origin.to_string()]);
        for &direction in directions {
            keep.extend(
                self.reach(origin, direction, max_depth)
                    .0
                    .into_keys()
                    .map(str::to_string),
            );
        }
        self.nodes.retain(|id, _| keep.contains(id));
        self.edges
            .retain(|(source, target), _| keep.contains(source) && keep.contains(target));
    }
}

/// The assets that the dashboards `published` use in their pinned commit.
pub fn pinned_closure(tree: Vec<LineageAsset>, published: &HashSet<String>) -> Vec<LineageAsset> {
    let mut keep: HashSet<String> = HashSet::new();
    let payload = |id: &str| tree.iter().find(|a| asset_id(a) == id).map(|a| &a.payload);
    let mut open: Vec<String> = published
        .iter()
        .map(|id| format!("dashboard:{id}"))
        .collect();
    while let Some(id) = open.pop() {
        match payload(&id) {
            Some(AssetPayload::Dashboard(d)) => {
                open.extend(d.layout.iter().map(|i| format!("chart:{}", i.chart_id)));
            }
            Some(AssetPayload::Chart(c)) => {
                open.push(format!("dataset:{}", c.dataset_id));
                open.extend(c.metric_ids.iter().map(|m| format!("metric:{m}")));
            }
            Some(AssetPayload::Metric(m)) => open.push(format!("dataset:{}", m.dataset_id)),
            Some(AssetPayload::Dataset(_)) => {}
            None => continue,
        }
        keep.insert(id);
    }
    tree.into_iter()
        .filter(|a| keep.contains(&asset_id(a)))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    High,
    Critical,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImpactedNode {
    pub node_id: String,
    pub kind: LineageNodeKind,
    pub name: String,
    pub distance: usize,
    pub severity: Severity,
    /// Column impact is milestone M3c.
    pub impacted_columns: Vec<String>,
    pub pinned_commit_id: Option<String>,
    pub reason: &'static str,
}

/// What `origin` affects, nearest first, and whether `max_depth` cut something off.
/// `pinned` holds one graph per published commit, with only the assets that its
/// published dashboards use (`FR-14`).
pub fn impact(
    head: &LineageGraph,
    pinned: &[(String, LineageGraph)],
    origin: &str,
    direction: Direction,
    max_depth: usize,
) -> (Vec<ImpactedNode>, bool) {
    let mut found: BTreeMap<String, ImpactedNode> = BTreeMap::new();
    let mut truncated = false;
    let graphs = pinned
        .iter()
        .map(|(commit, graph)| (Some(commit), graph))
        .chain([(None, head)]);
    for (commit, graph) in graphs {
        if !graph.contains(origin) {
            continue;
        }
        let (distances, cut) = graph.reach(origin, direction, max_depth);
        truncated |= cut;
        for (id, distance) in distances {
            let node = &graph.nodes[id];
            let (severity, reason) = rate(node, commit.is_some());
            let pinned_commit_id = commit.filter(|_| severity == Severity::Critical).cloned();
            match found.get_mut(id) {
                Some(known) => {
                    known.distance = known.distance.min(distance);
                    if severity > known.severity {
                        (known.severity, known.reason) = (severity, reason);
                        known.pinned_commit_id = pinned_commit_id;
                    }
                }
                None => {
                    found.insert(
                        id.to_string(),
                        ImpactedNode {
                            node_id: id.to_string(),
                            kind: node.kind,
                            name: node.name.clone(),
                            distance,
                            severity,
                            impacted_columns: Vec::new(),
                            pinned_commit_id,
                            reason,
                        },
                    );
                }
            }
        }
    }
    let mut found: Vec<_> = found.into_values().collect();
    found.sort_by(|a, b| (a.distance, &a.node_id).cmp(&(b.distance, &b.node_id)));
    (found, truncated)
}

fn rate(node: &LineageNode, pinned: bool) -> (Severity, &'static str) {
    use LineageNodeKind::*;
    match node.kind {
        Dashboard if pinned => (Severity::Critical, "Published. Viewers see this version."),
        Dashboard if node.is_published => (
            Severity::Critical,
            "Published. Only the draft uses this; viewers are affected after the next publish.",
        ),
        Dataset | Metric | Chart if pinned => (
            Severity::Critical,
            "A published dashboard uses this version.",
        ),
        Dashboard | Dataset | Metric | Chart => (Severity::High, "Not published."),
        DbtModel => (Severity::High, "A dbt model."),
        DbtTest => (Severity::Info, "A dbt test."),
        SourceTable | WarehouseTable | SyncPipeline | DbtSource => {
            (Severity::Info, "A step in between.")
        }
    }
}
