//! CLI integration test for `calma bench seed` and `calma bench run`
//! (`NFR-2`, `NFR-10`).

use std::process::Command;

use tempfile::TempDir;

/// Compiled `calma` binary under test.
const BIN: &str = env!("CARGO_BIN_EXE_calma");

/// A 32-byte hex master key fixture (not a secret).
const MASTER_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn bench_seed_and_run_report_all_five_endpoints_under_200ms_p95() {
    let temp = TempDir::new().expect("create temp CALMA_DATA_DIR");

    let seed = Command::new(BIN)
        .args(["bench", "seed", "--assets", "50", "--commits", "100"])
        .env("CALMA_DATA_DIR", temp.path())
        .env("CALMA_MASTER_KEY", MASTER_KEY)
        .env("CALMA_ENV", "development")
        .env("CALMA_LOG", "error")
        .output()
        .expect("run calma bench seed");
    assert!(
        seed.status.success(),
        "calma bench seed failed ({}):\nstdout: {}\nstderr: {}",
        seed.status,
        String::from_utf8_lossy(&seed.stdout),
        String::from_utf8_lossy(&seed.stderr),
    );

    let run = Command::new(BIN)
        .args(["bench", "run", "--iterations", "15", "--max-p95-ms", "200"])
        .env("CALMA_DATA_DIR", temp.path())
        .env("CALMA_MASTER_KEY", MASTER_KEY)
        .env("CALMA_ENV", "development")
        .env("CALMA_LOG", "error")
        .output()
        .expect("run calma bench run");
    assert!(
        run.status.success(),
        "calma bench run failed ({}):\nstdout: {}\nstderr: {}",
        run.status,
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr),
    );

    let stdout = String::from_utf8(run.stdout).expect("stdout is UTF-8");
    let report: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("bench run stdout must be valid JSON");

    assert_eq!(report["pass"], serde_json::json!(true));
    assert_eq!(report["iterations"], serde_json::json!(15));
    let endpoints = report["endpoints"]
        .as_array()
        .expect("endpoints must be a JSON array");
    assert_eq!(
        endpoints.len(),
        5,
        "expected exactly 5 benchmarked endpoints, got {report}"
    );

    let expected_prefixes = [
        "GET /api/v1/workspace",
        "GET /api/v1/dashboards",
        "GET /api/v1/commits",
        "GET /api/v1/commits/diff",
        "GET /api/v1/blame",
    ];
    for prefix in expected_prefixes {
        let ep = endpoints
            .iter()
            .find(|e| e["name"].as_str().unwrap_or_default().starts_with(prefix))
            .unwrap_or_else(|| panic!("missing endpoint '{prefix}' in report: {report}"));
        let p95 = ep["p95Ms"].as_f64().expect("p95Ms must be a number");
        assert!(
            p95 < 200.0,
            "endpoint '{prefix}' exceeded 200ms p95: {p95:.2}ms"
        );
        assert_eq!(ep["status"], serde_json::json!(200));
    }
}
