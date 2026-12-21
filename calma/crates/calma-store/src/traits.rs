//! Async repository traits.
//!
//! The traits are storage-agnostic on purpose (`FR-2`): the M1 implementation
//! is SQLite/WAL, and a future PostgreSQL metadata store must be able to
//! satisfy the very same traits without touching the API or auth layers.

use async_trait::async_trait;
use calma_core::ApiError;

use crate::models::{
    AuditEvent, ConnectorRecord, DiscoveredTable, PublishedDashboardSummary, Session, User,
};

/// CRUD access to the `users` table.
#[async_trait]
pub trait UserRepo {
    /// Inserts a new user. Fails with `ErrorCode::Conflict` when the id or the
    /// email is already taken.
    async fn create_user(&self, user: &User) -> Result<(), ApiError>;

    /// Looks a user up by primary key.
    async fn get_user_by_id(&self, id: &str) -> Result<Option<User>, ApiError>;

    /// Looks a user up by email. Callers must normalize the email
    /// (`trim().to_ascii_lowercase()`) before calling.
    async fn get_user_by_email(&self, email: &str) -> Result<Option<User>, ApiError>;

    /// Lists the users, ordered by creation time.
    ///
    /// `limit` caps the number of returned rows (`None` = no cap); `offset`
    /// skips the first rows. The HTTP layer always passes a cap, so the
    /// endpoint cannot be turned into an unbounded read.
    async fn list_users(&self, limit: Option<i64>, offset: i64) -> Result<Vec<User>, ApiError>;

    /// Updates an existing user row.
    async fn update_user(&self, user: &User) -> Result<(), ApiError>;

    /// Deletes a user; its sessions cascade away via the foreign key.
    /// Returns `false` when no such user exists.
    async fn delete_user(&self, id: &str) -> Result<bool, ApiError>;
}

/// Access to the `sessions` table.
#[async_trait]
pub trait SessionRepo {
    /// Inserts a new session row.
    async fn create_session(&self, session: &Session) -> Result<(), ApiError>;

    /// Looks a session up by its primary key (the SHA-256 hex of the token).
    async fn get_session(&self, id: &str) -> Result<Option<Session>, ApiError>;

    /// Deletes a single session. Returns `false` when no such session exists.
    async fn delete_session(&self, id: &str) -> Result<bool, ApiError>;

    /// Revokes every session of a user and returns the number of deleted rows.
    async fn revoke_user_sessions(&self, user_id: &str) -> Result<u64, ApiError>;
}

/// Append-only access to the `audit_events` table.
#[async_trait]
pub trait AuditRepo {
    /// Appends an audit event.
    async fn insert_audit_event(&self, event: &AuditEvent) -> Result<(), ApiError>;

    /// Lists the most recent audit events, newest first, capped at `limit`
    /// rows when `limit` is `Some`.
    async fn list_audit_events(&self, limit: Option<i64>) -> Result<Vec<AuditEvent>, ApiError>;
}

/// CRUD access to the `connectors` table.
#[async_trait]
pub trait ConnectorRepo {
    /// Inserts a new connector.
    async fn create_connector(&self, connector: &ConnectorRecord) -> Result<(), ApiError>;

    /// Looks a connector up by primary key.
    async fn get_connector(&self, id: &str) -> Result<Option<ConnectorRecord>, ApiError>;

    /// Lists all connectors.
    async fn list_connectors(&self) -> Result<Vec<ConnectorRecord>, ApiError>;

    /// Updates an existing connector row.
    async fn update_connector(&self, connector: &ConnectorRecord) -> Result<(), ApiError>;

    /// Deletes a connector; its data source tables cascade away via the
    /// foreign key. Returns `false` when no such connector exists.
    async fn delete_connector(&self, id: &str) -> Result<bool, ApiError>;

    /// Replaces the discovered tables of a connector with the given set.
    ///
    /// The replacement happens in one transaction, so a failed discovery
    /// never leaves a half-updated table list behind (`FR-7`).
    async fn replace_discovered_tables(
        &self,
        connector_id: &str,
        tables: &[DiscoveredTable],
    ) -> Result<(), ApiError>;

    /// Lists the discovered tables of a connector, ordered by schema and name.
    async fn list_discovered_tables(
        &self,
        connector_id: &str,
    ) -> Result<Vec<DiscoveredTable>, ApiError>;

    /// Sets the `is_queryable` flag of a discovered table (`FR-10`).
    ///
    /// Returns `false` when no such table exists.
    async fn set_table_queryable(
        &self,
        table_id: &str,
        is_queryable: bool,
    ) -> Result<bool, ApiError>;
}

/// Read-only access to published dashboards (`FR-15`).
#[async_trait]
pub trait DashboardReadRepo {
    /// Lists dashboards that carry a non-null `published_commit_id`.
    async fn list_published_dashboards(&self) -> Result<Vec<PublishedDashboardSummary>, ApiError>;
}
