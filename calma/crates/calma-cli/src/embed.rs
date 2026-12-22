//! The embedded single-page application (`NFR-5`, `NFR-8`).
//!
//! The compiled SPA (`calma/web/dist`) is embedded into the binary at build
//! time with `rust-embed`, so a release build has **no** runtime dependency
//! on Node.js, npm or any asset directory on disk.
//!
//! Two rules govern the routing of the embedded assets (Review Focus #5):
//!
//! * an unknown `/api/...` path MUST answer with the JSON `404 NOT_FOUND`
//!   envelope — never with `index.html`;
//! * a missing file below `/assets/` MUST answer with `404` as well, because
//!   handing `index.html` to a JavaScript request would answer a module
//!   request with HTML and leave the page blank.
//!
//! Every other unmatched path is a client-side route of the SPA and is
//! answered with the embedded `index.html`.
//!
//! The build order is enforced by the build script of this crate: the
//! binary cannot be compiled before the SPA has been built (see `build.rs`).

use std::time::Instant;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{header, HeaderValue};
use axum::response::{IntoResponse, Response};
use calma_api::{is_api_path, ApiFailure};
use calma_core::{ApiError, ErrorCode};
use rust_embed::{EmbeddedFile, RustEmbed};

/// The built SPA, embedded into the binary.
///
/// The folder is relative to the crate root, i.e. `calma/web/dist`.
#[derive(RustEmbed)]
#[folder = "../../web/dist/"]
pub struct WebAssets;

/// The SPA shell — the entry point of every client-side route.
const INDEX_HTML: &str = "index.html";

/// The directory that holds the content-hashed build artifacts.
const ASSET_DIR: &str = "assets/";

/// Serve the embedded SPA for every path that the API router did not match.
pub async fn spa_handler(request: Request) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    // The SPA fallback replaces the fallback of the API router *after* the
    // request-logging middleware was applied, so the middleware never sees
    // an SPA request. The request id is therefore assigned here, echoed to
    // the client in the `x-request-id` header and used in the structured
    // log line, so that the log and the response agree (`NFR-6`).
    let request_id = request_id_of(&request);
    let started = Instant::now();

    let mut response = serve_path(&path);

    if let Ok(value) = HeaderValue::from_str(&request_id) {
        response.headers_mut().insert("x-request-id", value);
    }

    tracing::info!(
        request_id = %request_id,
        user_id = "-",
        method = %method,
        path = %path,
        status = response.status().as_u16(),
        duration_ms = started.elapsed().as_millis() as u64,
        "http_request"
    );

    response
}

/// The id of the current request: the propagated `x-request-id` of the
/// client or a fresh UUID.
///
/// The rules are the ones of the API request-logging middleware: a header
/// that is empty or longer than 128 characters is ignored.
fn request_id_of(request: &Request) -> String {
    request
        .headers()
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
        .filter(|value| !value.is_empty() && value.len() <= 128)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
}

/// Resolve a path against the embedded assets.
fn serve_path(path: &str) -> Response {
    // An API path never escapes the JSON error envelope — even if it reaches
    // this fallback (Review Focus #5). The prefix is recognized by the
    // shared guard of the API crate, so that the encoded and doubled
    // variants (`/api%2Fv1%2Fnope`, `//api/v1/nope`) cannot slip through
    // and be answered with the SPA shell.
    if is_api_path(path) {
        return not_found_response(&format!(
            "the requested API resource '{path}' does not exist"
        ));
    }

    let trimmed = path.trim_start_matches('/');
    let asset_path = if trimmed.is_empty() {
        INDEX_HTML
    } else {
        trimmed
    };

    if let Some(file) = WebAssets::get(asset_path) {
        return asset_response(asset_path, &file);
    }

    // A missing build artifact is a genuine 404: answering with `index.html`
    // would hand HTML to a JavaScript or CSS request.
    if trimmed.starts_with(ASSET_DIR) || looks_like_a_file(trimmed) {
        return not_found_response(&format!("the requested resource '{path}' does not exist"));
    }

    // Everything else is a client-side route of the SPA: serve the shell.
    match WebAssets::get(INDEX_HTML) {
        Some(file) => asset_response(INDEX_HTML, &file),
        None => not_found_response("the embedded SPA is missing from this binary"),
    }
}

/// Whether the last path segment looks like a file name (i.e. it has an
/// extension) rather than a client-side route.
fn looks_like_a_file(path: &str) -> bool {
    let segment = path.rsplit('/').next().unwrap_or_default();
    match segment.rfind('.') {
        // A dot-file (`.well-known/…`) is a path, not an extension.
        Some(index) => index > 0,
        None => false,
    }
}

/// Content-Security-Policy for every embedded SPA response: defence in depth
/// against stored XSS (no inline/remote script, no plugins, no `<base>`).
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; \
     style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; \
     object-src 'none'; base-uri 'none'";

/// Render an embedded file with its media type.
fn asset_response(path: &str, file: &EmbeddedFile) -> Response {
    let mime = mime_guess::from_path(path).first_or_octet_stream();

    let mut response = Response::new(Body::from(file.data.to_vec()));
    if let Ok(value) = HeaderValue::from_str(mime.as_ref()) {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CONTENT_SECURITY_POLICY),
    );

    // The build artifacts carry a content hash in their name, so they can be
    // cached forever.
    if path.starts_with(ASSET_DIR) {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
    }

    response
}

/// The JSON `404 NOT_FOUND` envelope of the Calma error contract.
fn not_found_response(message: &str) -> Response {
    ApiFailure::from(ApiError::new(404, ErrorCode::NotFound, message)).into_response()
}
