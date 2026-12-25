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

/// The hard ceiling of the query timeout in milliseconds (`NFR-4`).
pub const MAX_QUERY_TIMEOUT_MS: u64 = 60_000;
/// The hard ceiling of the returned rows (`NFR-4`).
pub const MAX_QUERY_ROWS: u64 = 50_000;
/// The hard ceiling of the transferred bytes — 20 MiB (`NFR-4`).
pub const MAX_QUERY_BYTES: u64 = 20_971_520;
/// The default ceiling of an uploaded file — 200 MB (`FR-8`).
pub const DEFAULT_MAX_UPLOAD_BYTES: u64 = 209_715_200;

/// The default query timeout in milliseconds.
const DEFAULT_QUERY_TIMEOUT_MS: u64 = 30_000;
/// The default number of returned rows.
const DEFAULT_QUERY_MAX_ROWS: u64 = 10_000;
/// The default number of transferred bytes — 5 MiB.
const DEFAULT_QUERY_MAX_BYTES: u64 = 5_242_880;

/// The safety caps of the query plane (`NFR-4`).
///
/// The caps are **ceilings**, not suggestions: a value above the ceiling is
/// clamped down, so neither an operator nor a client can talk the server
/// out of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryCaps {
    /// The execution timeout in milliseconds.
    pub timeout_ms: u64,
    /// The maximum number of returned rows.
    pub max_rows: u64,
    /// The maximum number of transferred bytes.
    pub max_bytes: u64,
}

impl QueryCaps {
    /// Build the caps, clamping every value to its hard ceiling.
    pub fn new(timeout_ms: u64, max_rows: u64, max_bytes: u64) -> Self {
        Self {
            timeout_ms: timeout_ms.min(MAX_QUERY_TIMEOUT_MS),
            max_rows: max_rows.min(MAX_QUERY_ROWS),
            max_bytes: max_bytes.min(MAX_QUERY_BYTES),
        }
    }
}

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
        Self::parse_variable("CALMA_CONNECTOR_HOST_ALLOWLIST", raw)
    }

    fn parse_variable(variable: &str, raw: &str) -> Result<Self, String> {
        if raw.trim().is_empty() {
            return Err(format!("{variable} must not be empty"));
        }

        let mut networks = Vec::new();
        let mut hosts = Vec::new();

        for part in raw.split(',') {
            let token = part.trim();
            if token.is_empty() {
                return Err(format!("{variable} contains an empty entry"));
            }

            if token.contains('/') {
                let net = token
                    .parse::<IpNet>()
                    .map_err(|_| format!("{variable} contains invalid CIDR entry '{token}'"))?;
                networks.push(net);
            } else if let Ok(ip) = token.parse::<IpAddr>() {
                networks.push(IpNet::from(ip));
            } else {
                let host = token.to_ascii_lowercase();
                if !is_valid_hostname(&host) {
                    return Err(format!("{variable} contains invalid host entry '{token}'"));
                }
                hosts.push(host);
            }
        }

        if networks.is_empty() && hosts.is_empty() {
            return Err(format!("{variable} must not be empty"));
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
    /// Alert destinations that may have a private address or use plain HTTP
    /// (`Spec 03 FR-17`). Unset means none, in every mode.
    pub alert_host_allowlist: Option<HostAllowlist>,
    pub allowed_origins: Vec<String>,
    pub session_ttl_secs: u64,
    pub bootstrap_token: Option<SecretString>,
    pub shutdown_timeout_secs: u64,
    /// The safety caps of the query plane (`NFR-4`).
    pub query_caps: QueryCaps,
    /// The ceiling of an uploaded file in bytes (`FR-8`).
    pub max_upload_bytes: u64,
    /// Optional host root directory confining `local_path` dbt projects (`Spec 02 FR-2`).
    pub dbt_projects_root: Option<PathBuf>,
    /// Optional pre-provisioned Python interpreter for `dbt` (`Spec 02 FR-4`).
    pub python_bin: Option<PathBuf>,
    /// Optional `uv` binary override for managed `dbt` venv provisioning (`Spec 02 FR-4`).
    pub uv_bin: Option<PathBuf>,
    /// Optional local wheelhouse path for air-gapped `uv pip install` (`Spec 02 FR-4`).
    pub uv_find_links: Option<PathBuf>,
    /// When `true`, forbids outbound network downloads during `dbt` provisioning (`Spec 02 FR-4`).
    pub dbt_offline: bool,
}

impl fmt::Debug for AppConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppConfig")
            .field("env", &self.env)
            .field("data_dir", &self.data_dir)
            .field("port", &self.port)
            .field("master_key", &"[REDACTED]")
            .field("host_allowlist", &self.host_allowlist)
            .field("alert_host_allowlist", &self.alert_host_allowlist)
            .field("allowed_origins", &self.allowed_origins)
            .field("session_ttl_secs", &self.session_ttl_secs)
            .field("bootstrap_token", &self.bootstrap_token)
            .field("shutdown_timeout_secs", &self.shutdown_timeout_secs)
            .field("query_caps", &self.query_caps)
            .field("max_upload_bytes", &self.max_upload_bytes)
            .field("dbt_projects_root", &self.dbt_projects_root)
            .field("python_bin", &self.python_bin)
            .field("uv_bin", &self.uv_bin)
            .field("uv_find_links", &self.uv_find_links)
            .field("dbt_offline", &self.dbt_offline)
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
        // Absolute, because the dbt child runs with the project dir as its cwd.
        let data_dir = std::path::absolute(&data_dir)
            .map_err(|e| format!("invalid CALMA_DATA_DIR '{}': {e}", data_dir.display()))?;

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

        let alert_host_allowlist = env
            .get("CALMA_ALERT_HOST_ALLOWLIST")
            .filter(|raw| !raw.trim().is_empty())
            .map(|raw| HostAllowlist::parse_variable("CALMA_ALERT_HOST_ALLOWLIST", raw))
            .transpose()?;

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

        // The query caps are clamped to the hard ceilings of `NFR-4`: an
        // operator may lower them, never raise them.
        let query_caps = QueryCaps::new(
            parse_positive_u64(
                env.get("CALMA_QUERY_TIMEOUT_MS").map(String::as_str),
                "CALMA_QUERY_TIMEOUT_MS",
                DEFAULT_QUERY_TIMEOUT_MS,
            )?,
            parse_positive_u64(
                env.get("CALMA_QUERY_MAX_ROWS").map(String::as_str),
                "CALMA_QUERY_MAX_ROWS",
                DEFAULT_QUERY_MAX_ROWS,
            )?,
            parse_positive_u64(
                env.get("CALMA_QUERY_MAX_BYTES").map(String::as_str),
                "CALMA_QUERY_MAX_BYTES",
                DEFAULT_QUERY_MAX_BYTES,
            )?,
        );

        let max_upload_bytes = parse_positive_u64(
            env.get("CALMA_MAX_UPLOAD_BYTES").map(String::as_str),
            "CALMA_MAX_UPLOAD_BYTES",
            DEFAULT_MAX_UPLOAD_BYTES,
        )?;

        let dbt_projects_root = parse_optional_path(env.get("CALMA_DBT_PROJECTS_ROOT"));
        let python_bin = parse_optional_path(env.get("CALMA_PYTHON"));
        let uv_bin = parse_optional_path(env.get("CALMA_UV_BIN"));
        let uv_find_links = parse_optional_path(env.get("CALMA_UV_FIND_LINKS"));
        let dbt_offline = parse_bool_flag(
            env.get("CALMA_DBT_OFFLINE").map(String::as_str),
            "CALMA_DBT_OFFLINE",
            false,
        )?;

        Ok(Self {
            env: env_mode,
            data_dir,
            port,
            master_key,
            host_allowlist,
            alert_host_allowlist,
            allowed_origins,
            session_ttl_secs,
            bootstrap_token,
            shutdown_timeout_secs,
            query_caps,
            max_upload_bytes,
            dbt_projects_root,
            python_bin,
            uv_bin,
            uv_find_links,
            dbt_offline,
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

fn parse_optional_path(raw: Option<&String>) -> Option<PathBuf> {
    raw.map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn parse_bool_flag(raw: Option<&str>, name: &str, default: bool) -> Result<bool, String> {
    match raw.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") => Ok(default),
        Some("1") | Some("true") => Ok(true),
        Some("0") | Some("false") => Ok(false),
        Some(other) => Err(format!(
            "invalid {name} '{other}': expected 'true', 'false', '1', or '0'"
        )),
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
