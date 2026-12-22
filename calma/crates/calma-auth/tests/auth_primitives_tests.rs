//! Auth primitive tests for Calma Spec 01 Milestone M1 (`FR-4`, `NFR-1`,
//! `EC-9`, `EC-12`, Review Focus #2).

use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, Instant};

use calma_auth::{
    generate_session_token, hash_password, hash_session_token, normalize_email, require_role,
    verify_csrf_origin, verify_password, IssuedToken, LoginRateLimiter, SESSION_COOKIE_NAME,
};
use calma_core::ErrorCode;
use calma_store::UserRole;
use http::header::{ORIGIN, REFERER};
use http::{HeaderMap, HeaderValue, Method};
use sha2::{Digest, Sha256};

const WINDOW_SECS: u64 = 900;

fn ip(last: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(203, 0, 113, last))
}

#[test]
fn argon2id_hash_meets_nfr1_params_and_verifies() {
    let password = "correct horse battery staple";
    let hash = hash_password(password).expect("password hashing must succeed");

    assert!(
        hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
        "PHC string must use the NFR-1 minimum argon2id parameters, got: {hash}"
    );
    assert!(
        !hash.contains(password),
        "the PHC string must not embed the plaintext password"
    );

    assert!(
        verify_password(password, &hash),
        "correct password must verify"
    );
    assert!(
        !verify_password("wrong password", &hash),
        "wrong password must not verify"
    );

    // Malformed hashes must return `false` instead of panicking.
    for malformed in [
        "",
        "not-a-phc-string",
        "$argon2id$v=19$m=19456,t=2,p=1$",
        "$argon2id$v=19$m=19456,t=2,p=1$AAAA$AAAA",
        "$argon2i$v=19$m=19456,t=2,p=1$AAAAAAAAAAAAAAAAAAAAAA$AAAA",
    ] {
        assert!(
            !verify_password(password, malformed),
            "malformed hash {malformed:?} must not verify"
        );
    }
}

#[test]
fn opaque_session_token_is_random_and_sha256_hashed() {
    let first: IssuedToken = generate_session_token();
    let second: IssuedToken = generate_session_token();

    assert_ne!(
        first.raw_cookie_value, second.raw_cookie_value,
        "two issued tokens must differ"
    );
    assert_ne!(first.token_sha256, second.token_sha256);

    assert_eq!(
        hash_session_token(&first.raw_cookie_value),
        first.token_sha256,
        "the stored id must be the SHA-256 hex of the raw cookie value"
    );
    assert_eq!(first.token_sha256.len(), 64, "SHA-256 hex is 64 characters");
    assert!(
        first
            .token_sha256
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
        "the stored id must be lowercase hex"
    );

    // The stored id is pinned to an independently computed SHA-256 digest —
    // a shape-only check would also be satisfied by an identity function.
    let mut hasher = Sha256::new();
    hasher.update(first.raw_cookie_value.as_bytes());
    let expected_digest = hex::encode(hasher.finalize());
    assert_eq!(
        first.token_sha256, expected_digest,
        "the stored id must be the lowercase hex SHA-256 of the raw cookie value"
    );
    assert_ne!(
        first.token_sha256, first.raw_cookie_value,
        "the stored id must not be the raw cookie value"
    );

    assert_eq!(SESSION_COOKIE_NAME, "calma_session");

    assert_eq!(
        normalize_email("  Ops@Example.COM  "),
        "ops@example.com",
        "emails must be trimmed and lowercased (Review Focus #2)"
    );
}

#[test]
fn issued_token_debug_redacts_the_raw_cookie_value() {
    let token: IssuedToken = generate_session_token();
    let rendered = format!("{token:?}");

    assert!(
        !rendered.contains(&token.raw_cookie_value),
        "the Debug output must not contain the raw bearer token, got: {rendered}"
    );
    assert!(
        rendered.contains("[REDACTED]"),
        "the Debug output must mark the raw cookie value as redacted, got: {rendered}"
    );
    assert!(
        rendered.contains(&token.token_sha256),
        "the Debug output may keep the SHA-256 digest, got: {rendered}"
    );
}

#[test]
fn rate_limiter_blocks_sixth_failure_by_email_or_ip_case_insensitive() {
    let limiter = LoginRateLimiter::new(5, WINDOW_SECS);
    let now = Instant::now();
    let attacker_ip = ip(1);
    let other_ip = ip(2);

    // Attempts 1..=5 are allowed; the 6th is blocked.
    for attempt in 1..=5 {
        assert!(
            limiter.check("Ops@Example.com ", attacker_ip, now).is_ok(),
            "attempt {attempt} must still be allowed"
        );
        limiter.record_failure("Ops@Example.com ", attacker_ip, now);
    }

    // The 6th attempt for the same email is blocked, even from a new IP.
    let retry_after = limiter
        .check("ops@example.com", other_ip, now)
        .expect_err("the 6th attempt must be blocked");
    assert!(retry_after > 0, "Retry-After must be positive");

    // The 6th attempt from the same IP is blocked, even for another email.
    let retry_after = limiter
        .check("someone-else@example.com", attacker_ip, now)
        .expect_err("the 6th attempt from the same IP must be blocked");
    assert!(retry_after > 0, "Retry-After must be positive");

    // After the window elapses the block is lifted.
    let later = now + Duration::from_secs(WINDOW_SECS + 1);
    assert!(
        limiter.check("ops@example.com", attacker_ip, later).is_ok(),
        "the window must expire"
    );

    // Clearing the email counter resets only the email bucket.
    let limiter = LoginRateLimiter::new(5, WINDOW_SECS);
    limiter.record_failure("ops@example.com", attacker_ip, now);
    limiter.clear_email("Ops@Example.com ");
    assert!(
        limiter.check("ops@example.com", other_ip, now).is_ok(),
        "clear_email must reset the email counter"
    );
}

#[test]
fn rate_limiter_window_expires_exactly_at_window_boundary() {
    let limiter = LoginRateLimiter::new(1, WINDOW_SECS);
    let now = Instant::now();
    let attacker_ip = ip(3);

    limiter.record_failure("ops@example.com", attacker_ip, now);

    // One second before the window elapses the failure still blocks.
    let just_inside = now + Duration::from_secs(WINDOW_SECS - 1);
    let retry_after = limiter
        .check("ops@example.com", attacker_ip, just_inside)
        .expect_err("a failure inside the window must still block");
    assert!(retry_after > 0, "Retry-After must be positive");

    // Exactly `window_secs` later the failure has expired.
    let exactly_at = now + Duration::from_secs(WINDOW_SECS);
    assert!(
        limiter
            .check("ops@example.com", attacker_ip, exactly_at)
            .is_ok(),
        "a failure recorded exactly window_secs ago must no longer block"
    );
}

#[test]
fn csrf_blocks_missing_or_foreign_origin_on_mutating_methods() {
    let allowed = vec!["https://app.example.com".to_string()];

    // Safe methods never require an origin header.
    let empty = HeaderMap::new();
    for method in [Method::GET, Method::HEAD, Method::OPTIONS] {
        assert!(
            verify_csrf_origin(&method, &empty, Some("localhost:8080"), &allowed).is_ok(),
            "{method} must not require an origin"
        );
    }

    // Mutating methods without Origin or Referer are rejected.
    for method in [Method::POST, Method::PATCH, Method::DELETE] {
        let err = verify_csrf_origin(&method, &empty, Some("localhost:8080"), &allowed)
            .expect_err("a mutating request without origin headers must be rejected");
        assert_eq!(err.status, 403, "expected HTTP 403 for {method}");
        assert_eq!(
            err.code,
            ErrorCode::Forbidden,
            "expected FORBIDDEN for {method}"
        );
    }

    // A matching Origin passes.
    let mut headers = HeaderMap::new();
    headers.insert(ORIGIN, HeaderValue::from_static("http://localhost:8080"));
    assert!(
        verify_csrf_origin(&Method::POST, &headers, Some("localhost:8080"), &allowed).is_ok(),
        "a same-origin request must pass"
    );

    // An explicitly allowed Origin passes.
    headers.insert(ORIGIN, HeaderValue::from_static("https://app.example.com"));
    assert!(
        verify_csrf_origin(&Method::POST, &headers, Some("localhost:8080"), &allowed).is_ok(),
        "an allow-listed origin must pass"
    );

    // The Referer is used when Origin is absent.
    let mut referer_headers = HeaderMap::new();
    referer_headers.insert(
        REFERER,
        HeaderValue::from_static("http://localhost:8080/connectors"),
    );
    assert!(
        verify_csrf_origin(
            &Method::POST,
            &referer_headers,
            Some("localhost:8080"),
            &allowed
        )
        .is_ok(),
        "a same-origin Referer must pass"
    );

    // A cross-site origin is rejected.
    headers.insert(ORIGIN, HeaderValue::from_static("https://evil.example"));
    let err = verify_csrf_origin(&Method::POST, &headers, Some("localhost:8080"), &allowed)
        .expect_err("a cross-site origin must be rejected");
    assert_eq!(err.status, 403, "expected HTTP 403 for a cross-site origin");
    assert_eq!(err.code, ErrorCode::Forbidden, "expected FORBIDDEN");
}

#[test]
fn csrf_origin_parser_rejects_malformed_authorities() {
    let allowed = vec!["https://app.example.com".to_string()];

    // Malformed `Origin` headers must be rejected instead of being
    // truncated into a possibly-foreign authority.
    for malformed in [
        "http://localhost:8080#@evil.example",
        "http://localhost:8080/../evil",
        "http://localhost:8080, https://evil.example",
        "http://user@localhost:8080",
    ] {
        let mut headers = HeaderMap::new();
        headers.insert(ORIGIN, HeaderValue::from_str(malformed).unwrap());
        let err = verify_csrf_origin(&Method::POST, &headers, Some("localhost:8080"), &allowed)
            .expect_err("a malformed Origin must be rejected");
        assert_eq!(err.status, 403, "expected HTTP 403 for Origin {malformed}");
        assert_eq!(err.code, ErrorCode::Forbidden, "expected FORBIDDEN");
    }

    // An invalid `Origin` must not fall back to a valid `Referer`.
    let mut headers = HeaderMap::new();
    headers.insert(
        ORIGIN,
        HeaderValue::from_static("http://localhost:8080#@evil.example"),
    );
    headers.insert(
        REFERER,
        HeaderValue::from_static("http://localhost:8080/connectors"),
    );
    let err = verify_csrf_origin(&Method::POST, &headers, Some("localhost:8080"), &allowed)
        .expect_err("an invalid Origin must not fall back to the Referer");
    assert_eq!(err.status, 403, "expected HTTP 403 for an invalid Origin");

    // The host is compared case-insensitively.
    let mut headers = HeaderMap::new();
    headers.insert(ORIGIN, HeaderValue::from_static("http://LOCALHOST:8080"));
    assert!(
        verify_csrf_origin(&Method::POST, &headers, Some("localhost:8080"), &allowed).is_ok(),
        "the host must be compared case-insensitively"
    );

    // An omitted default port equals the explicit default port.
    let mut headers = HeaderMap::new();
    headers.insert(ORIGIN, HeaderValue::from_static("http://localhost"));
    assert!(
        verify_csrf_origin(&Method::POST, &headers, Some("localhost:80"), &allowed).is_ok(),
        "http://localhost must equal the server authority localhost:80"
    );
    let err = verify_csrf_origin(&Method::POST, &headers, Some("localhost:8080"), &allowed)
        .expect_err("http://localhost must not match the server authority localhost:8080");
    assert_eq!(err.status, 403, "expected HTTP 403 for a different port");

    // A `Referer` may carry a path and a query.
    let mut headers = HeaderMap::new();
    headers.insert(
        REFERER,
        HeaderValue::from_static("http://localhost:8080/connectors?x=1"),
    );
    assert!(
        verify_csrf_origin(&Method::POST, &headers, Some("localhost:8080"), &allowed).is_ok(),
        "a same-origin Referer with a path and query must pass"
    );
}

#[test]
fn rbac_enforces_role_matrix() {
    let err = require_role(UserRole::Viewer, &[UserRole::Admin, UserRole::Editor])
        .expect_err("a viewer must not pass an admin/editor matrix");
    assert_eq!(err.status, 403, "expected HTTP 403 for a viewer");
    assert_eq!(err.code, ErrorCode::Forbidden, "expected FORBIDDEN");

    assert!(
        require_role(UserRole::Admin, &[UserRole::Admin]).is_ok(),
        "an admin must pass the admin matrix"
    );
    assert!(
        require_role(UserRole::Editor, &[UserRole::Admin, UserRole::Editor]).is_ok(),
        "an editor must pass the admin/editor matrix"
    );

    // An empty allowlist must deny every role.
    let err =
        require_role(UserRole::Admin, &[]).expect_err("an empty allowlist must deny an admin");
    assert_eq!(err.status, 403, "expected HTTP 403 for an empty allowlist");
    assert_eq!(err.code, ErrorCode::Forbidden, "expected FORBIDDEN");
}
