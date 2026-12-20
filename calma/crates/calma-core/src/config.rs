use std::collections::HashMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::IpAddr;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use ipnet::IpNet;
use rand::{rngs::OsRng, RngCore};

use crate::SecretString;

const DEFAULT_DATA_DIR: &str = "./data";
const DEFAULT_PORT: u16 = 8080;
const DEFAULT_SESSION_TTL_SECS: u64 = 43_200;
const DEFAULT_SHUTDOWN_TIMEOUT_SECS: u64 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvMode {
    Development,
    Production,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostAllowlist {
    networks: Vec<IpNet>,
    hosts: Vec<String>,
}

impl HostAllowlist {
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.trim().is_empty() {
            return Err("CALMA_CONNECTOR_HOST_ALLOWLIST must not be empty".to_string());
        }

        let mut networks = Vec::new();
        let mut hosts = Vec::new();

        for part in raw.split(',') {
            let token = part.trim();
            if token.is_empty() {
                return Err("CALMA_CONNECTOR_HOST_ALLOWLIST contains an empty entry".to_string());
            }

            if token.contains('/') {
                let net = token.parse::<IpNet>().map_err(|_| {
                    format!("CALMA_CONNECTOR_HOST_ALLOWLIST contains invalid CIDR entry '{token}'")
                })?;
                networks.push(net);
            } else if let Ok(ip) = token.parse::<IpAddr>() {
                networks.push(IpNet::from(ip));
            } else {
                let host = token.to_ascii_lowercase();
                if !is_valid_hostname(&host) {
                    return Err(format!(
                        "CALMA_CONNECTOR_HOST_ALLOWLIST contains invalid host entry '{token}'"
                    ));
                }
                hosts.push(host);
            }
        }

        if networks.is_empty() && hosts.is_empty() {
            return Err("CALMA_CONNECTOR_HOST_ALLOWLIST must not be empty".to_string());
        }

        Ok(Self { networks, hosts })
    }

    pub fn allows_ip(&self, ip: IpAddr) -> bool {
        self.networks.iter().any(|net| net.contains(&ip))
    }

    pub fn allows_host(&self, host: &str) -> bool {
        let normalized = host.trim().to_ascii_lowercase();
        if normalized.is_empty() {
            return false;
        }
        if let Ok(ip) = normalized.parse::<IpAddr>() {
            return self.allows_ip(ip);
        }
        self.hosts.iter().any(|entry| entry == &normalized)
    }
}

fn is_valid_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() == 4
        && labels
            .iter()
            .all(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_digit()))
    {
        // Reject malformed dotted-quad IPv4 such as "999.0.0.1".
        return false;
    }
    labels.iter().all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

#[derive(Clone)]
pub struct AppConfig {
    pub env: EnvMode,
    pub data_dir: PathBuf,
    pub port: u16,
    pub master_key: [u8; 32],
    pub host_allowlist: Option<HostAllowlist>,
    pub allowed_origins: Vec<String>,
    pub session_ttl_secs: u64,
    pub bootstrap_token: Option<SecretString>,
    pub shutdown_timeout_secs: u64,
}

impl fmt::Debug for AppConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppConfig")
            .field("env", &self.env)
            .field("data_dir", &self.data_dir)
            .field("port", &self.port)
            .field("master_key", &"[REDACTED]")
            .field("host_allowlist", &self.host_allowlist)
            .field("allowed_origins", &self.allowed_origins)
            .field("session_ttl_secs", &self.session_ttl_secs)
            .field("bootstrap_token", &self.bootstrap_token)
            .field("shutdown_timeout_secs", &self.shutdown_timeout_secs)
            .finish()
    }
}

impl AppConfig {
    pub fn from_env() -> Result<Self, String> {
        let map: HashMap<String, String> = std::env::vars().collect();
        Self::from_env_map(&map)
    }

    pub fn from_env_map(env: &HashMap<String, String>) -> Result<Self, String> {
        let env_mode = parse_env_mode(env.get("CALMA_ENV").map(String::as_str))?;

        let data_dir = env
            .get("CALMA_DATA_DIR")
            .map(|v| v.trim())
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_DATA_DIR));

        let port = parse_positive_u16(
            env.get("CALMA_PORT").map(String::as_str),
            "CALMA_PORT",
            DEFAULT_PORT,
        )?;

        let master_key = match (
            env_mode,
            env.get("CALMA_MASTER_KEY")
                .map(|v| v.trim())
                .filter(|v| !v.is_empty()),
        ) {
            (_, Some(raw)) => parse_master_key(raw)?,
            (EnvMode::Production, None) => {
                return Err(
                    "CALMA_MASTER_KEY must be set to a 32-byte key (base64 or 64-char hex) when CALMA_ENV=production"
                        .to_string(),
                );
            }
            (EnvMode::Development, None) => load_or_create_dev_master_key(&data_dir)?,
        };

        let host_allowlist = match (
            env_mode,
            env.get("CALMA_CONNECTOR_HOST_ALLOWLIST")
                .map(|v| v.as_str()),
        ) {
            (EnvMode::Production, None) => {
                return Err(
                    "CALMA_CONNECTOR_HOST_ALLOWLIST must be set and non-empty when CALMA_ENV=production"
                        .to_string(),
                );
            }
            (EnvMode::Production, Some(raw)) => Some(HostAllowlist::parse(raw)?),
            (EnvMode::Development, Some(raw)) if !raw.trim().is_empty() => {
                Some(HostAllowlist::parse(raw)?)
            }
            (EnvMode::Development, _) => {
                tracing::warn!(
                    "development mode active: CALMA_CONNECTOR_HOST_ALLOWLIST is unset; all connector hosts are permitted"
                );
                None
            }
        };

        let allowed_origins = env
            .get("CALMA_ALLOWED_ORIGINS")
            .map(|raw| {
                raw.split(',')
                    .map(|s| s.trim().trim_end_matches('/').to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let session_ttl_secs = parse_positive_u64(
            env.get("CALMA_SESSION_TTL_SECS").map(String::as_str),
            "CALMA_SESSION_TTL_SECS",
            DEFAULT_SESSION_TTL_SECS,
        )?;

        let bootstrap_token = env
            .get("CALMA_BOOTSTRAP_TOKEN")
            .map(|v| v.trim())
            .filter(|v| !v.is_empty())
            .map(SecretString::new);

        let shutdown_timeout_secs = parse_positive_u64(
            env.get("CALMA_SHUTDOWN_TIMEOUT_SECS").map(String::as_str),
            "CALMA_SHUTDOWN_TIMEOUT_SECS",
            DEFAULT_SHUTDOWN_TIMEOUT_SECS,
        )?;

        Ok(Self {
            env: env_mode,
            data_dir,
            port,
            master_key,
            host_allowlist,
            allowed_origins,
            session_ttl_secs,
            bootstrap_token,
            shutdown_timeout_secs,
        })
    }
}

fn parse_env_mode(raw: Option<&str>) -> Result<EnvMode, String> {
    match raw.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("development") | Some("test") => Ok(EnvMode::Development),
        Some("production") => Ok(EnvMode::Production),
        Some(other) => Err(format!(
            "invalid CALMA_ENV '{other}': expected 'development', 'test', or 'production'"
        )),
    }
}

fn parse_positive_u16(raw: Option<&str>, name: &str, default: u16) -> Result<u16, String> {
    match raw.map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(default),
        Some(val) => {
            let parsed = val
                .parse::<u16>()
                .map_err(|_| format!("invalid {name}: expected port in 1..=65535"))?;
            if parsed == 0 {
                return Err(format!("invalid {name}: expected port in 1..=65535"));
            }
            Ok(parsed)
        }
    }
}

fn parse_positive_u64(raw: Option<&str>, name: &str, default: u64) -> Result<u64, String> {
    match raw.map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(default),
        Some(val) => {
            let parsed = val
                .parse::<u64>()
                .map_err(|_| format!("invalid {name}: expected positive integer"))?;
            if parsed == 0 {
                return Err(format!("invalid {name}: expected positive integer"));
            }
            Ok(parsed)
        }
    }
}

fn parse_master_key(raw: &str) -> Result<[u8; 32], String> {
    let trimmed = raw.trim();
    let decoded = if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        hex::decode(trimmed).map_err(|_| {
            "CALMA_MASTER_KEY must be valid base64 or 64-char hex encoding 32 bytes".to_string()
        })?
    } else {
        BASE64.decode(trimmed).map_err(|_| {
            "CALMA_MASTER_KEY must be valid base64 or 64-char hex encoding 32 bytes".to_string()
        })?
    };

    decoded
        .try_into()
        .map_err(|_| "CALMA_MASTER_KEY must decode to exactly 32 bytes".to_string())
}

fn load_or_create_dev_master_key(data_dir: &Path) -> Result<[u8; 32], String> {
    fs::create_dir_all(data_dir).map_err(|e| {
        format!(
            "failed to create CALMA_DATA_DIR '{}': {e}",
            data_dir.display()
        )
    })?;

    let key_path = data_dir.join("master.key");
    if key_path.exists() {
        let raw = fs::read_to_string(&key_path).map_err(|e| {
            format!(
                "failed to read dev master key '{}': {e}",
                key_path.display()
            )
        })?;
        let key = parse_master_key(&raw)?;
        tracing::warn!(
            path = %key_path.display(),
            "development mode active: loaded local master.key"
        );
        return Ok(key);
    }

    let mut key = [0u8; 32];
    OsRng.fill_bytes(&mut key);
    let encoded = hex::encode(key);

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600);

    match opts.open(&key_path) {
        Ok(mut file) => {
            #[cfg(unix)]
            fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600)).map_err(|e| {
                format!(
                    "failed to set 0600 permissions on '{}': {e}",
                    key_path.display()
                )
            })?;
            file.write_all(encoded.as_bytes()).map_err(|e| {
                format!(
                    "failed to write dev master key '{}': {e}",
                    key_path.display()
                )
            })?;
            tracing::warn!(
                path = %key_path.display(),
                "development mode active: generated local master.key (0600)"
            );
            Ok(key)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let raw = fs::read_to_string(&key_path).map_err(|err| {
                format!(
                    "failed to read dev master key '{}': {err}",
                    key_path.display()
                )
            })?;
            parse_master_key(&raw)
        }
        Err(e) => Err(format!(
            "failed to create dev master key '{}': {e}",
            key_path.display()
        )),
    }
}
