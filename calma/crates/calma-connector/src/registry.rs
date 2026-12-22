//! The registry: which engine serves which connector type (`FR-6`).
//!
//! The registry is a pure lookup table — it opens no socket and knows no
//! secret. The drivers register themselves; `calma-api` asks the registry
//! for the engine of a connector and gets a fresh instance per call, so an
//! engine never holds state between two requests.

use std::collections::BTreeMap;

use crate::engine::ConnectorEngine;
use crate::error::{EngineError, EngineResult};

/// A factory of engine instances.
pub type EngineFactory = Box<dyn Fn() -> Box<dyn ConnectorEngine> + Send + Sync>;

/// The engines of the server, keyed by the connector type they serve.
#[derive(Default)]
pub struct EngineRegistry {
    factories: BTreeMap<String, EngineFactory>,
}

impl EngineRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// A registry preloaded with the three built-in Spec 01 engines
    /// (`postgres`, `clickhouse`, `local_file`).
    pub fn with_default_engines() -> Self {
        let mut registry = Self::new();
        registry.register(
            "postgres",
            Box::new(|| Box::new(crate::postgres::PostgresEngine::new())),
        );
        registry.register(
            "clickhouse",
            Box::new(|| Box::new(crate::clickhouse::ClickHouseEngine::new())),
        );
        registry.register(
            "local_file",
            Box::new(|| Box::new(crate::local_file::LocalFileEngine::new())),
        );
        registry
    }

    /// Register the engine of a connector type.
    ///
    /// A later registration of the same type replaces the earlier one.
    pub fn register(&mut self, connector_type: &str, factory: EngineFactory) {
        self.factories
            .insert(connector_type.to_ascii_lowercase(), factory);
    }

    /// The engine of a connector type.
    ///
    /// An unknown type is an error, never a panic and never a silent
    /// fallback to some other engine.
    pub fn engine_for(&self, connector_type: &str) -> EngineResult<Box<dyn ConnectorEngine>> {
        let key = connector_type.trim().to_ascii_lowercase();
        self.factories
            .get(&key)
            .map(|factory| factory())
            .ok_or_else(|| {
                EngineError::Upstream(format!("the connector type '{key}' is not supported"))
            })
    }

    /// Whether a connector type has an engine.
    pub fn supports(&self, connector_type: &str) -> bool {
        self.factories
            .contains_key(&connector_type.trim().to_ascii_lowercase())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyEngine;

    #[async_trait::async_trait]
    impl ConnectorEngine for DummyEngine {
        fn connector_type(&self) -> &'static str {
            "dummy"
        }

        async fn discover(
            &self,
            _ctx: &crate::engine::EngineContext<'_>,
        ) -> crate::error::EngineResult<Vec<crate::engine::DiscoveredTable>> {
            Ok(Vec::new())
        }

        async fn execute_parameterized(
            &self,
            _ctx: &crate::engine::EngineContext<'_>,
            _sql: &str,
            _params: &[crate::engine::QueryParam],
            _caps: &calma_core::QueryCaps,
        ) -> crate::error::EngineResult<crate::engine::QueryOutcome> {
            Ok(crate::engine::QueryOutcome::default())
        }
    }

    #[test]
    fn an_unknown_connector_type_is_an_error() {
        let registry = EngineRegistry::new();
        assert!(!registry.supports("postgres"));
        let error = registry.engine_for("postgres").err().expect("must fail");
        assert!(matches!(error, EngineError::Upstream(_)), "{error:?}");
    }

    #[test]
    fn a_registered_type_is_served_ignoring_the_case() {
        let mut registry = EngineRegistry::new();
        registry.register(
            "postgres",
            Box::new(|| Box::new(DummyEngine) as Box<dyn ConnectorEngine>),
        );
        assert!(registry.supports("Postgres"));
        let engine = match registry.engine_for(" POSTGRES ") {
            Ok(engine) => engine,
            Err(error) => panic!("must be found: {error:?}"),
        };
        // The dummy engine stands in for the PostgreSQL driver here.
        assert_eq!(engine.connector_type(), "dummy");
    }
}
