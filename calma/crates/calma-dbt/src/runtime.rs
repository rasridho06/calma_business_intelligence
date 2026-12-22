//! Python / `uv` `dbt-core` runtime probe and air-gapped provisioning
//! (`Spec 02 FR-3`, `FR-4`, `AC-1`, `EC-5`).

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use calma_core::AppConfig;
use serde::{Deserialize, Serialize};

use crate::error::DbtError;

const VERSIONS_TOML: &str = include_str!("../../../ci/versions.toml");

const PROBE_SCRIPT: &str = r#"
import importlib.util, json, sys
out = {
    "python_version": f"{sys.version_info.major}.{sys.version_info.minor}.{sys.version_info.micro}",
    "dbt_core_version": None,
    "adapters": [],
}
try:
    import dbt.version
    out["dbt_core_version"] = str(dbt.version.__version__)
except Exception:
    pass
for name in ("postgres", "clickhouse"):
    if importlib.util.find_spec(f"dbt.adapters.{name}") is not None:
        out["adapters"].append(name)
print(json.dumps(out))
"#;

/// Pinned `[dbt]` tool versions loaded from `calma/ci/versions.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedDbtVersions {
    pub python: String,
    pub dbt_core: String,
    pub dbt_postgres: String,
    pub dbt_clickhouse: String,
}

/// Parses `[dbt]` pins from the embedded `calma/ci/versions.toml`.
pub fn pinned_dbt_versions() -> PinnedDbtVersions {
    let mut in_dbt = false;
    let mut python = String::from("3.12");
    let mut dbt_core = String::from("1.11.6");
    let mut dbt_postgres = String::from("1.10.0");
    let mut dbt_clickhouse = String::from("1.10.0");

    for raw_line in VERSIONS_TOML.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_dbt = line == "[dbt]";
            continue;
        }
        if !in_dbt {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
            match k.trim() {
                "python" => python = val,
                "dbt_core" => dbt_core = val,
                "dbt_postgres" => dbt_postgres = val,
                "dbt_clickhouse" => dbt_clickhouse = val,
                _ => {}
            }
        }
    }

    PinnedDbtVersions {
        python,
        dbt_core,
        dbt_postgres,
        dbt_clickhouse,
    }
}

/// Resolution mode reported by `GET /api/v1/dbt/runtime` (`FR-3`, `FR-4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DbtRuntimeMode {
    PreprovisionedPython,
    ManagedUv,
    Unavailable,
}

impl DbtRuntimeMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            DbtRuntimeMode::PreprovisionedPython => "preprovisioned_python",
            DbtRuntimeMode::ManagedUv => "managed_uv",
            DbtRuntimeMode::Unavailable => "unavailable",
        }
    }
}

/// Read-only runtime probe snapshot (`Spec 02 FR-3`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbtRuntimeStatus {
    pub available: bool,
    pub mode: DbtRuntimeMode,
    pub offline_mode: bool,
    pub python_version: Option<String>,
    pub dbt_core_version: Option<String>,
    pub installed_adapters: Vec<String>,
    pub last_error: Option<String>,
}

/// Resolved Python interpreter ready to invoke `python -m dbt.cli.main`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDbtRuntime {
    pub python_bin: PathBuf,
    pub venv_dir: Option<PathBuf>,
    pub mode: DbtRuntimeMode,
}

/// RAII advisory file lock guard for `CALMA_DATA_DIR/dbt-venv.lock` (`EC-5`).
pub struct VenvLockGuard {
    file: File,
}

impl Drop for VenvLockGuard {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Acquires an exclusive advisory lock on `lock_path` (`EC-5`).
pub fn acquire_venv_lock(lock_path: &Path) -> Result<VenvLockGuard, DbtError> {
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            DbtError::RuntimeUnavailable(format!("failed to create dbt-venv lock dir: {e}"))
        })?;
    }
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lock_path)
        .map_err(|e| {
            DbtError::RuntimeUnavailable(format!("failed to open {}: {e}", lock_path.display()))
        })?;
    file.lock().map_err(|e| {
        DbtError::RuntimeUnavailable(format!("failed to lock {}: {e}", lock_path.display()))
    })?;
    Ok(VenvLockGuard { file })
}

#[derive(Debug, Deserialize)]
struct RawProbeOutput {
    python_version: Option<String>,
    dbt_core_version: Option<String>,
    adapters: Vec<String>,
}

fn managed_venv_dir(config: &AppConfig) -> PathBuf {
    config.data_dir.join("dbt-venv")
}

fn venv_python_path(venv_dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        venv_dir.join("Scripts").join("python.exe")
    }
    #[cfg(not(windows))]
    {
        venv_dir.join("bin").join("python")
    }
}

fn probe_python_executable(python_bin: &Path) -> Result<RawProbeOutput, String> {
    if !python_bin.is_file() {
        return Err(format!(
            "python interpreter not found at '{}'",
            python_bin.display()
        ));
    }

    let mut cmd = Command::new(python_bin);
    cmd.env_clear();
    if let Ok(path) = std::env::var("PATH") {
        cmd.env("PATH", path);
    }
    cmd.env("PYTHONIOENCODING", "utf-8");
    cmd.args(["-c", PROBE_SCRIPT])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn '{}': {e}", python_bin.display()))?;

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("python runtime probe timed out after 10s".to_string());
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(format!("failed while waiting for python probe: {e}")),
        }
    }

    let output = child
        .wait_with_output()
        .map_err(|e| format!("failed to read python probe output: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "python probe exited with {}: {}",
            output.status,
            stderr.trim()
        ));
    }
    serde_json::from_slice::<RawProbeOutput>(&output.stdout)
        .map_err(|e| format!("invalid python probe JSON: {e}"))
}

fn resolve_uv_binary(config: &AppConfig) -> Option<PathBuf> {
    if let Some(explicit) = &config.uv_bin {
        if explicit.is_file() {
            return Some(explicit.clone());
        }
        return None;
    }
    let bundled = config.data_dir.join("bin").join("uv");
    if bundled.is_file() {
        return Some(bundled);
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("uv");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Probes the configured Python / `uv` `dbt` runtime without side effects
/// (`Spec 02 FR-3`, `AC-1`).
pub fn probe_dbt_runtime(config: &AppConfig) -> DbtRuntimeStatus {
    // Precedence 1: Explicit CALMA_PYTHON
    if let Some(py) = &config.python_bin {
        return match probe_python_executable(py) {
            Ok(info) => {
                let available = info.dbt_core_version.is_some() && !info.adapters.is_empty();
                let last_error = if info.dbt_core_version.is_none() {
                    Some(format!(
                        "CALMA_PYTHON '{}' does not have dbt-core installed",
                        py.display()
                    ))
                } else if info.adapters.is_empty() {
                    Some(format!(
                        "CALMA_PYTHON '{}' has no supported dbt adapters (dbt-postgres/dbt-clickhouse)",
                        py.display()
                    ))
                } else {
                    None
                };
                DbtRuntimeStatus {
                    available,
                    mode: if available {
                        DbtRuntimeMode::PreprovisionedPython
                    } else {
                        DbtRuntimeMode::Unavailable
                    },
                    offline_mode: config.dbt_offline,
                    python_version: info.python_version,
                    dbt_core_version: info.dbt_core_version,
                    installed_adapters: info.adapters,
                    last_error,
                }
            }
            Err(err) => DbtRuntimeStatus {
                available: false,
                mode: DbtRuntimeMode::Unavailable,
                offline_mode: config.dbt_offline,
                python_version: None,
                dbt_core_version: None,
                installed_adapters: Vec::new(),
                last_error: Some(err),
            },
        };
    }

    // Precedence 2: Existing managed uv venv (`CALMA_DATA_DIR/dbt-venv`)
    let venv_dir = managed_venv_dir(config);
    let venv_py = venv_python_path(&venv_dir);
    if venv_py.is_file() {
        return match probe_python_executable(&venv_py) {
            Ok(info) => {
                let available = info.dbt_core_version.is_some() && !info.adapters.is_empty();
                let last_error = if available {
                    None
                } else {
                    Some("managed dbt-venv is missing dbt-core or adapters".to_string())
                };
                DbtRuntimeStatus {
                    available,
                    mode: if available {
                        DbtRuntimeMode::ManagedUv
                    } else {
                        DbtRuntimeMode::Unavailable
                    },
                    offline_mode: config.dbt_offline,
                    python_version: info.python_version,
                    dbt_core_version: info.dbt_core_version,
                    installed_adapters: info.adapters,
                    last_error,
                }
            }
            Err(err) => DbtRuntimeStatus {
                available: false,
                mode: DbtRuntimeMode::Unavailable,
                offline_mode: config.dbt_offline,
                python_version: None,
                dbt_core_version: None,
                installed_adapters: Vec::new(),
                last_error: Some(err),
            },
        };
    }

    // Not yet initialized: report whether uv can provision or why it's unavailable.
    if config.dbt_offline && config.uv_find_links.is_none() {
        return DbtRuntimeStatus {
            available: false,
            mode: DbtRuntimeMode::Unavailable,
            offline_mode: true,
            python_version: None,
            dbt_core_version: None,
            installed_adapters: Vec::new(),
            last_error: Some(
                "CALMA_DBT_OFFLINE=true and neither CALMA_PYTHON nor CALMA_UV_FIND_LINKS is configured"
                    .to_string(),
            ),
        };
    }

    match resolve_uv_binary(config) {
        Some(_) => DbtRuntimeStatus {
            available: false,
            mode: DbtRuntimeMode::ManagedUv,
            offline_mode: config.dbt_offline,
            python_version: None,
            dbt_core_version: None,
            installed_adapters: Vec::new(),
            last_error: Some(
                "managed uv virtualenv not yet provisioned; will initialize on first dbt run"
                    .to_string(),
            ),
        },
        None => DbtRuntimeStatus {
            available: false,
            mode: DbtRuntimeMode::Unavailable,
            offline_mode: config.dbt_offline,
            python_version: None,
            dbt_core_version: None,
            installed_adapters: Vec::new(),
            last_error: Some("neither CALMA_PYTHON nor uv binary was found".to_string()),
        },
    }
}

/// Returns `true` when `config` can neither use an existing runtime nor
/// provision one via `uv` (used by `POST /runs` to fail fast with `503`).
pub fn runtime_cannot_be_provisioned(config: &AppConfig, status: &DbtRuntimeStatus) -> bool {
    if status.available {
        return false;
    }
    if config.python_bin.is_some() {
        return true;
    }
    if config.dbt_offline && config.uv_find_links.is_none() {
        return true;
    }
    resolve_uv_binary(config).is_none()
}

/// Resolves `CALMA_PYTHON` or initializes/verifies the managed `uv` virtualenv
/// under `CALMA_DATA_DIR/dbt-venv.lock` (`Spec 02 FR-4`, `EC-5`).
pub fn resolve_or_provision_runtime(
    config: &AppConfig,
    required_adapter: &str,
) -> Result<ResolvedDbtRuntime, DbtError> {
    let adapter_pkg = match required_adapter {
        "postgres" => "dbt-postgres",
        "clickhouse" => "dbt-clickhouse",
        other => {
            return Err(DbtError::Validation(format!(
                "unsupported dbt adapter '{other}'"
            )))
        }
    };

    // Precedence 1: CALMA_PYTHON (never invokes uv or network)
    if let Some(py) = &config.python_bin {
        let info = probe_python_executable(py).map_err(DbtError::RuntimeUnavailable)?;
        if info.dbt_core_version.is_none() {
            return Err(DbtError::RuntimeUnavailable(format!(
                "CALMA_PYTHON '{}' is missing required Python package 'dbt-core'",
                py.display()
            )));
        }
        if !info.adapters.iter().any(|a| a == required_adapter) {
            return Err(DbtError::RuntimeUnavailable(format!(
                "CALMA_PYTHON '{}' is missing required Python package '{adapter_pkg}'",
                py.display()
            )));
        }
        return Ok(ResolvedDbtRuntime {
            python_bin: py.clone(),
            venv_dir: None,
            mode: DbtRuntimeMode::PreprovisionedPython,
        });
    }

    // Precedence 2: Managed uv virtualenv serialized by dbt-venv.lock (EC-5)
    let lock_path = config.data_dir.join("dbt-venv.lock");
    let _lock = acquire_venv_lock(&lock_path)?;

    let venv_dir = managed_venv_dir(config);
    let venv_py = venv_python_path(&venv_dir);
    if venv_py.is_file() {
        if let Ok(info) = probe_python_executable(&venv_py) {
            if info.dbt_core_version.is_some()
                && info.adapters.iter().any(|a| a == required_adapter)
            {
                return Ok(ResolvedDbtRuntime {
                    python_bin: venv_py,
                    venv_dir: Some(venv_dir),
                    mode: DbtRuntimeMode::ManagedUv,
                });
            }
        }
    }

    if config.dbt_offline && config.uv_find_links.is_none() {
        return Err(DbtError::RuntimeUnavailable(
            "CALMA_DBT_OFFLINE=true prevents downloading dbt packages without CALMA_PYTHON or CALMA_UV_FIND_LINKS"
                .to_string(),
        ));
    }

    let uv_bin = resolve_uv_binary(config).ok_or_else(|| {
        DbtError::RuntimeUnavailable(
            "uv binary not found and CALMA_PYTHON is not configured".to_string(),
        )
    })?;

    let pins = pinned_dbt_versions();
    let mut venv_cmd = Command::new(&uv_bin);
    venv_cmd
        .args(["venv", "--clear", "--python", &pins.python])
        .arg(&venv_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if config.dbt_offline {
        venv_cmd.arg("--offline");
    }
    let venv_out = run_cmd_with_timeout(venv_cmd, Duration::from_secs(120), "uv venv")?;
    if !venv_out.status.success() {
        return Err(DbtError::RuntimeUnavailable(format!(
            "uv venv failed: {}",
            String::from_utf8_lossy(&venv_out.stderr).trim()
        )));
    }

    let mut pip_cmd = Command::new(&uv_bin);
    pip_cmd.args(["pip", "install", "--python"]).arg(&venv_py);
    if let Some(find_links) = &config.uv_find_links {
        pip_cmd
            .arg("--no-index")
            .arg("--find-links")
            .arg(find_links);
    }
    if config.dbt_offline {
        pip_cmd.arg("--offline");
    }
    pip_cmd
        .arg(format!("dbt-core=={}", pins.dbt_core))
        .arg(format!("dbt-postgres=={}", pins.dbt_postgres))
        .arg(format!("dbt-clickhouse=={}", pins.dbt_clickhouse))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let pip_out = run_cmd_with_timeout(pip_cmd, Duration::from_secs(300), "uv pip install")?;
    if !pip_out.status.success() {
        return Err(DbtError::RuntimeUnavailable(format!(
            "uv pip install failed: {}",
            String::from_utf8_lossy(&pip_out.stderr).trim()
        )));
    }

    let info = probe_python_executable(&venv_py).map_err(DbtError::RuntimeUnavailable)?;
    if info.dbt_core_version.is_none() || !info.adapters.iter().any(|a| a == required_adapter) {
        return Err(DbtError::RuntimeUnavailable(format!(
            "provisioned dbt-venv is missing dbt-core or '{adapter_pkg}'"
        )));
    }

    Ok(ResolvedDbtRuntime {
        python_bin: venv_py,
        venv_dir: Some(venv_dir),
        mode: DbtRuntimeMode::ManagedUv,
    })
}

fn run_cmd_with_timeout(
    mut cmd: Command,
    timeout: Duration,
    label: &str,
) -> Result<std::process::Output, DbtError> {
    let mut child = cmd
        .spawn()
        .map_err(|e| DbtError::RuntimeUnavailable(format!("failed to run {label}: {e}")))?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                return child.wait_with_output().map_err(|e| {
                    DbtError::RuntimeUnavailable(format!("failed to collect {label} output: {e}"))
                });
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(DbtError::RuntimeUnavailable(format!(
                        "{label} timed out after {}s",
                        timeout.as_secs()
                    )));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                return Err(DbtError::RuntimeUnavailable(format!(
                    "failed waiting on {label}: {e}"
                )));
            }
        }
    }
}
