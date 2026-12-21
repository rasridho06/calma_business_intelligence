//! The single definition of "this path addresses the API".
//!
//! The API surface of Calma lives below `/api`. A path that addresses it must
//! **never** be answered with the HTML of the single-page application: a
//! client that expects JSON would receive a document it cannot parse, and a
//! browser that follows an API link would be shown an empty page.
//!
//! The check is deliberately made on the **decoded** path with repeated
//! slashes collapsed, so that the encoded and doubled variants of an API
//! path (`/api%2Fv1%2Fnope`, `//api/v1/nope`, `/%61pi/v1`) cannot escape the
//! JSON error envelope (Review Focus #5).
//!
//! This module is the only place where the prefix is defined: both the API
//! router and the SPA fallback of the single binary use [`is_api_path`], so
//! the two can never drift apart again.

/// Whether a request path addresses the API surface.
///
/// A path addresses the API when it is `/api` itself or a path below it
/// (`/api/...`). The comparison is made on the percent-decoded path with
/// repeated slashes collapsed, so the encoded and doubled variants of an API
/// path are recognized as well.
pub fn is_api_path(path: &str) -> bool {
    let decoded = percent_decode(path);
    let normalized = collapse_slashes(&decoded);

    normalized == "/api" || normalized.starts_with("/api/")
}

/// Decode the percent-escapes of a path.
///
/// The result is only used to classify the path, never to look a file up:
/// an invalid escape sequence is kept verbatim, so that a path can never be
/// turned into something else than what the client asked for.
fn percent_decode(path: &str) -> String {
    percent_encoding::percent_decode_str(path)
        .decode_utf8_lossy()
        .into_owned()
}

/// Collapse repeated slashes into a single one (`//api//v1` → `/api/v1`).
fn collapse_slashes(path: &str) -> String {
    let mut collapsed = String::with_capacity(path.len());
    let mut previous_was_slash = false;

    for character in path.chars() {
        if character == '/' {
            if previous_was_slash {
                continue;
            }
            previous_was_slash = true;
        } else {
            previous_was_slash = false;
        }
        collapsed.push(character);
    }

    collapsed
}

#[cfg(test)]
mod tests {
    use super::is_api_path;

    #[test]
    fn api_paths_are_recognized() {
        assert!(is_api_path("/api"));
        assert!(is_api_path("/api/"));
        assert!(is_api_path("/api/v1/health"));
        assert!(is_api_path("/api/v1/nope"));
    }

    #[test]
    fn encoded_and_doubled_api_paths_are_recognized() {
        assert!(is_api_path("/api%2Fv1%2Fnope"));
        assert!(is_api_path("/api%2fv1"));
        assert!(is_api_path("//api/v1/nope"));
        assert!(is_api_path("/%61pi/v1/health"));
        assert!(is_api_path("/api//v1//health"));
    }

    #[test]
    fn non_api_paths_are_not_recognized() {
        assert!(!is_api_path("/"));
        assert!(!is_api_path("/dashboards/123"));
        assert!(!is_api_path("/apifoo"));
        assert!(!is_api_path("/assets/index.js"));
        assert!(!is_api_path("/apiary/v1"));
    }
}
