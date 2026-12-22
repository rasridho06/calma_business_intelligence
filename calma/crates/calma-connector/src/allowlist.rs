//! The host allowlist of the data plane (`FR-6`, `EC-13`).
//!
//! The check is done **at connect time**, right before a socket is opened:
//! a connector that was created while the allowlist was empty must not
//! become an SSRF scanner once the allowlist is set. The host is resolved and
//! **every** resolved address must be allowed — a host that resolves to an
//! allowed *and* a forbidden address is rejected as well (DNS rebinding).

use std::net::IpAddr;

use calma_core::HostAllowlist;

use crate::error::{EngineError, EngineResult};

/// Whether **every** resolved address of a host is allowed.
///
/// The resolved address set must be non-empty and fully covered by the
/// allowlist.
pub fn every_address_allowed(allowlist: &HostAllowlist, addresses: &[IpAddr]) -> bool {
    !addresses.is_empty() && addresses.iter().all(|ip| allowlist.allows_ip(*ip))
}

/// Reject a host that is not covered by the allowlist.
///
/// Without an allowlist (development mode) every host is permitted — the
/// server logs that at startup. With an allowlist the host is resolved and
/// every resolved address must be allowed; the check happens **before** a
/// socket is opened.
pub async fn ensure_host_allowed(
    allowlist: Option<&HostAllowlist>,
    host: &str,
    port: Option<u16>,
) -> EngineResult<()> {
    let Some(allowlist) = allowlist else {
        return Ok(());
    };

    let host = host.trim();
    if host.is_empty() {
        return Err(EngineError::HostNotAllowed(
            "the connector host must not be empty".to_string(),
        ));
    }

    // An explicitly listed host name is accepted as it is.
    if allowlist.allows_host(host) {
        return Ok(());
    }

    let port = port.unwrap_or(5432);
    let addresses = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| {
            EngineError::HostNotAllowed("the connector host could not be resolved".to_string())
        })?
        .map(|address| address.ip())
        .collect::<Vec<IpAddr>>();

    if !every_address_allowed(allowlist, &addresses) {
        return Err(EngineError::HostNotAllowed(
            "the connector host is not allowed by CALMA_CONNECTOR_HOST_ALLOWLIST".to_string(),
        ));
    }

    Ok(())
}
