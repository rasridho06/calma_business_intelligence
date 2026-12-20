//! The build-order guard of the Calma binary (`NFR-5`, `NFR-8`).
//!
//! The single binary embeds the built SPA (`calma/web/dist`). `rust-embed`
//! does **not** fail the build when the folder is empty, so a release binary
//! could silently ship without any asset and answer every request with
//! `404 the embedded SPA is missing from this binary`.
//!
//! This build script turns that into a loud, actionable build failure: the
//! SPA has to be built before the Rust binary is compiled.
//!
//! The CI builds the SPA first and downloads the artifact into
//! `calma/web/dist` before the Rust jobs run, so the guard is satisfied
//! there.

use std::path::PathBuf;

/// The entry point of the built SPA — the file whose absence means that the
/// SPA has not been built.
const INDEX_HTML: &str = "index.html";

fn main() {
    let dist = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web/dist");
    let index = dist.join(INDEX_HTML);

    // Rebuild the crate when the built SPA changes. `rust-embed` embeds the
    // files with `include_bytes!`, so the files themselves are tracked by
    // the compiler as well.
    println!("cargo:rerun-if-changed={}", dist.display());

    if !index.is_file() {
        eprintln!(
            "the Calma SPA has not been built: '{}' is missing.\n\
             The binary embeds the built SPA, so it cannot be compiled first.\n\
             Build the SPA and retry:\n\
             \n    cd calma/web && npm install && npm run build",
            index.display()
        );
        std::process::exit(1);
    }
}
