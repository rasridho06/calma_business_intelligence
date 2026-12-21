//! Calma core crate: fail-closed config, host allowlist, redaction, errors, and AES-256-GCM crypto.

pub mod config;
pub mod crypto;
pub mod error;
pub mod redaction;

pub use config::{AppConfig, EnvMode, HostAllowlist, QueryCaps};
pub use crypto::{EncryptedSecret, SecretCipher};
pub use error::{ApiError, ErrorCode};
pub use redaction::SecretString;
