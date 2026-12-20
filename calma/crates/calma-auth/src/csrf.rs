//! CSRF origin guard (`FR-4`, `EC-9`).
//!
//! Mutating requests to cookie-authenticated endpoints must carry an `Origin`
//! header (or a `Referer` header when `Origin` is absent) that matches the
//! server's own origin or an entry of `CALMA_ALLOWED_ORIGINS`. Requests
//! without either header are rejected — the check fails closed.
//!
//! The parser is deliberately strict: an `Origin` header must be exactly
//! `scheme://host[:port]` and a `Referer` header must not carry userinfo,
//! whitespace, commas or a fragment. Anything else is rejected instead of
//! being truncated into a possibly-foreign authority.

use calma_core::{ApiError, ErrorCode};
use http::header::{ORIGIN, REFERER};
use http::{HeaderMap, Method};

/// Methods that never mutate state and therefore need no origin check.
const SAFE_METHODS: [Method; 3] = [Method::GET, Method::HEAD, Method::OPTIONS];

/// Verify that a mutating request originates from the server itself or from
/// an explicitly allowed origin.
///
/// * `server_host` is the authority the server is reachable under (for
///   example `localhost:8080`); both `http://` and `https://` variants are
///   accepted.
/// * `allowed_origins` holds the configured `CALMA_ALLOWED_ORIGINS` entries.
pub fn verify_csrf_origin(
    method: &Method,
    headers: &HeaderMap,
    server_host: Option<&str>,
    allowed_origins: &[String],
) -> Result<(), ApiError> {
    if SAFE_METHODS.iter().any(|safe| safe == method) {
        return Ok(());
    }

    let origin = request_origin(headers).ok_or_else(forbidden)?;

    if let Some(host) = server_host {
        if origin.matches_server_host(host) {
            return Ok(());
        }
    }

    if allowed_origins
        .iter()
        .filter_map(|allowed| parse_configured_origin(allowed))
        .any(|allowed| allowed.same_origin(&origin))
    {
        return Ok(());
    }

    Err(forbidden())
}

/// Build the `403 FORBIDDEN` error. The rejected origin is not echoed back.
fn forbidden() -> ApiError {
    ApiError::new(403, ErrorCode::Forbidden, "cross-origin request rejected")
}

/// Extract the request origin from `Origin`, falling back to `Referer`.
///
/// `Origin` takes precedence: when it is present but malformed the request
/// is rejected — it never falls back to `Referer`.
fn request_origin(headers: &HeaderMap) -> Option<Origin> {
    if let Some(value) = headers.get(ORIGIN) {
        let raw = value.to_str().ok()?;
        if raw.eq_ignore_ascii_case("null") {
            return None;
        }
        return parse_origin_header(raw);
    }

    if let Some(value) = headers.get(REFERER) {
        let raw = value.to_str().ok()?;
        return parse_referer(raw);
    }

    None
}

/// A parsed origin: scheme, host and (optional) port.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Origin {
    scheme: String,
    host: String,
    port: Option<u16>,
}

impl Origin {
    /// The effective port: the explicit port, or the scheme's default port.
    fn effective_port(&self) -> Option<u16> {
        self.port.or_else(|| default_port(&self.scheme))
    }

    /// Whether this origin is the same origin as `other`.
    fn same_origin(&self, other: &Origin) -> bool {
        self.scheme == other.scheme
            && self.host == other.host
            && self.effective_port() == other.effective_port()
    }

    /// Whether this origin matches the server's own authority.
    ///
    /// The server authority carries no scheme, so an explicit port on either
    /// side must be equal, while an omitted port on the origin side is
    /// compared against the default port of the origin's scheme.
    fn matches_server_host(&self, server_host: &str) -> bool {
        // The server is reachable over plain HTTP and HTTPS only.
        if self.scheme != "http" && self.scheme != "https" {
            return false;
        }

        let Some((host, port)) = split_authority(server_host) else {
            return false;
        };

        if host != self.host {
            return false;
        }

        match (self.port, port) {
            (None, None) => true,
            (None, Some(server_port)) => default_port(&self.scheme) == Some(server_port),
            (Some(origin_port), None) => default_port(&self.scheme) == Some(origin_port),
            (Some(origin_port), Some(server_port)) => origin_port == server_port,
        }
    }
}

/// The default port of a scheme, if it has one.
fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    }
}

/// Parse an `Origin` header: exactly `scheme://host[:port]`, nothing else.
///
/// Path, query, fragment, userinfo, whitespace and commas are rejected.
fn parse_origin_header(raw: &str) -> Option<Origin> {
    if raw.is_empty() || contains_forbidden(raw) {
        return None;
    }

    let (scheme, rest) = raw.split_once("://")?;
    if !is_valid_scheme(scheme) {
        return None;
    }

    // No path, query or fragment may follow the authority.
    if rest.contains(['/', '?', '#']) {
        return None;
    }

    parse_authority(rest, scheme)
}

/// Parse a `Referer` header: the path and query are legitimate, everything
/// else that could hide a foreign authority is rejected.
fn parse_referer(raw: &str) -> Option<Origin> {
    if raw.is_empty() || contains_forbidden(raw) {
        return None;
    }

    // A fragment is never legitimate in a Referer used for an origin check.
    if raw.contains('#') {
        return None;
    }

    let (scheme, rest) = raw.split_once("://")?;
    if !is_valid_scheme(scheme) {
        return None;
    }

    let authority = rest.split(['/', '?']).next().unwrap_or("");
    parse_authority(authority, scheme)
}

/// Parse a configured allow-list entry. The configuration is trusted, so a
/// trailing path is tolerated — but the authority itself is parsed strictly.
fn parse_configured_origin(raw: &str) -> Option<Origin> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || contains_forbidden(trimmed) {
        return None;
    }

    let (scheme, rest) = trimmed.split_once("://")?;
    if !is_valid_scheme(scheme) {
        return None;
    }

    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    parse_authority(authority, scheme)
}

/// Reject whitespace and commas outright.
fn contains_forbidden(raw: &str) -> bool {
    raw.chars().any(|c| c.is_whitespace() || c == ',')
}

/// A scheme is a non-empty run of ASCII letters, digits, `+`, `-` or `.`.
fn is_valid_scheme(scheme: &str) -> bool {
    !scheme.is_empty()
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// Parse `host[:port]` into a normalized host and an optional port.
fn split_authority(authority: &str) -> Option<(String, Option<u16>)> {
    if authority.is_empty() || authority.contains('@') {
        return None;
    }

    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        // IPv6 literal: `[::1]` or `[::1]:8080`.
        let end = rest.find(']')?;
        let inner = &rest[..end];
        if inner.is_empty() || !inner.chars().all(|c| c.is_ascii_hexdigit() || c == ':') {
            return None;
        }
        let host = format!("[{inner}]");
        let after = &rest[end + 1..];
        let port = match after.strip_prefix(':') {
            Some(port) => Some(parse_port(port)?),
            None if after.is_empty() => None,
            None => return None,
        };
        (host, port)
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => {
                if host.contains(':') {
                    // A bare IPv6 address must be bracketed.
                    return None;
                }
                if !is_valid_host(host) {
                    return None;
                }
                (host.to_string(), Some(parse_port(port)?))
            }
            None => {
                if !is_valid_host(authority) {
                    return None;
                }
                (authority.to_string(), None)
            }
        }
    };

    if host.is_empty() {
        return None;
    }

    // Strip a trailing dot of the fully qualified domain name.
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }

    Some((host, port))
}

/// Build an origin from a `host[:port]` authority and a scheme.
fn parse_authority(authority: &str, scheme: &str) -> Option<Origin> {
    let (host, port) = split_authority(authority)?;

    Some(Origin {
        scheme: scheme.to_ascii_lowercase(),
        host,
        port,
    })
}

/// A port is a decimal number between 1 and 65535.
fn parse_port(raw: &str) -> Option<u16> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u32 = raw.parse().ok()?;
    if port == 0 || port > u32::from(u16::MAX) {
        return None;
    }
    Some(port as u16)
}

/// A host may only contain characters that cannot be used to smuggle a
/// different authority.
fn is_valid_host(host: &str) -> bool {
    host.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
}
