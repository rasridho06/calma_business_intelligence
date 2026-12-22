//! Redaction of driver error messages (`NFR-1`).
//!
//! A database driver happily puts the connection string into its error
//! message — and a connection string carries the password. Such a message
//! must never reach an HTTP response, a log line or `connectors.last_error`.
//!
//! The sanitizer is a **pure** function, so it can be unit-tested without a
//! database (`NFR-9` allows pure unit tests with fixtures).

/// The placeholder that replaces every secret.
const REDACTED: &str = "[REDACTED]";

/// The query parameters whose value is a secret.
const SECRET_PARAMETERS: [&str; 6] = ["password", "pwd", "pass", "secret", "token", "api_key"];

/// Remove the secrets from a driver error message.
///
/// The function removes
///
/// * the userinfo of a URL (`postgres://user:secret@host/db` → `postgres://[REDACTED]@host/db`),
/// * the value of a secret query parameter (`?password=secret` → `?password=[REDACTED]`),
/// * every occurrence of `secret` itself.
///
/// The useful part of the message survives: only the secret is replaced.
pub fn sanitize_error(text: &str) -> String {
    sanitize_error_with_secret(text, "")
}

/// Remove the secrets from a driver error message, including `secret`.
///
/// `secret` is the decrypted password of the connector; it is removed
/// wherever it appears, even in a message that carries no URL at all.
pub fn sanitize_error_with_secret(text: &str, secret: &str) -> String {
    let mut sanitized = redact_url_userinfo(text);
    sanitized = redact_query_parameters(&sanitized);

    if !secret.is_empty() {
        sanitized = sanitized.replace(secret, REDACTED);
    }

    sanitized
}

/// Replace the userinfo of every URL in the text.
fn redact_url_userinfo(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;

    while let Some(scheme_end) = rest.find("://") {
        let (before, after) = rest.split_at(scheme_end);
        result.push_str(before);
        result.push_str("://");

        // The authority starts behind the `://` and ends at the first '/',
        // '?' or '#'.
        let after = &after[3..];
        let authority_end = after.find(['/', '?', '#']).unwrap_or(after.len());
        let authority = &after[..authority_end];

        match authority.rfind('@') {
            Some(at) => {
                result.push_str(REDACTED);
                result.push_str(&authority[at..]);
            }
            None => result.push_str(authority),
        }

        rest = &after[authority_end..];
    }

    result.push_str(rest);
    result
}

/// Replace the value of every secret query parameter in the text.
fn redact_query_parameters(text: &str) -> String {
    let mut result = String::with_capacity(text.len());

    for (index, part) in text.split('&').enumerate() {
        if index > 0 {
            result.push('&');
        }

        let (prefix, candidate) = match part.split_once('?') {
            Some((before, after)) => (Some(before), after),
            None => (None, part),
        };

        match candidate.split_once('=') {
            Some((key, _)) if SECRET_PARAMETERS.contains(&key.to_ascii_lowercase().as_str()) => {
                if let Some(before) = prefix {
                    result.push_str(before);
                    result.push('?');
                }
                result.push_str(key);
                result.push('=');
                result.push_str(REDACTED);
            }
            _ => result.push_str(part),
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::{sanitize_error, sanitize_error_with_secret};

    #[test]
    fn the_userinfo_of_a_url_is_removed() {
        let sanitized = sanitize_error("connection failed: postgres://calma:s3cr3t@db:5432/x");
        assert!(!sanitized.contains("s3cr3t"), "{sanitized}");
        assert!(sanitized.contains("[REDACTED]@db:5432/x"), "{sanitized}");
        // The useful part of the message survives.
        assert!(sanitized.contains("connection failed"), "{sanitized}");
    }

    #[test]
    fn a_secret_query_parameter_is_removed() {
        let sanitized = sanitize_error("failed: http://ch:8123/?query=SELECT&password=hunter2");
        assert!(!sanitized.contains("hunter2"), "{sanitized}");
        assert!(sanitized.contains("password=[REDACTED]"), "{sanitized}");
        assert!(sanitized.contains("query=SELECT"), "{sanitized}");

        let first_param = sanitize_error("failed: http://ch:8123/?password=hunter2&query=SELECT");
        assert!(!first_param.contains("hunter2"), "{first_param}");
        assert!(
            first_param.contains("?password=[REDACTED]&query=SELECT"),
            "{first_param}"
        );

        let only_param = sanitize_error("failed: http://ch:8123/?password=a?b");
        assert!(!only_param.contains("a?b"), "{only_param}");
        assert!(only_param.contains("?password=[REDACTED]"), "{only_param}");
    }

    #[test]
    fn the_secret_itself_is_removed() {
        let sanitized = sanitize_error_with_secret("authentication failed for s3cr3t", "s3cr3t");
        assert!(!sanitized.contains("s3cr3t"), "{sanitized}");
        assert!(sanitized.contains("[REDACTED]"), "{sanitized}");
    }

    #[test]
    fn a_message_without_a_secret_is_unchanged() {
        let message = "connection refused: Connection refused (os error 111)";
        assert_eq!(sanitize_error(message), message);
    }

    #[test]
    fn a_url_without_userinfo_is_unchanged() {
        let message = "http://clickhouse:8123/?query=SELECT%201";
        assert_eq!(sanitize_error(message), message);
    }
}
