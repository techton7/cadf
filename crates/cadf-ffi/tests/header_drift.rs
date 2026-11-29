//! Automated `cbindgen` header drift test for `crates/cadf-ffi/include/cadf.h`.

use std::fs;
use std::path::PathBuf;

fn generate_header_string() -> String {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let config_path = crate_dir.join("cbindgen.toml");
    let config = cbindgen::Config::from_file(&config_path)
        .expect("failed to load crates/cadf-ffi/cbindgen.toml");
    let bindings = cbindgen::Builder::new()
        .with_crate(&crate_dir)
        .with_config(config)
        .generate()
        .expect("cbindgen failed to generate C header for cadf-ffi");

    let mut buf = Vec::new();
    bindings.write(&mut buf);
    String::from_utf8(buf).expect("generated cadf.h must be valid UTF-8")
}

#[test]
fn committed_cadf_header_matches_cbindgen_output_byte_for_byte() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let header_path = crate_dir.join("include").join("cadf.h");
    let generated = generate_header_string();

    if std::env::var("CADF_UPDATE_HEADER").as_deref() == Ok("1") {
        if let Some(parent) = header_path.parent() {
            fs::create_dir_all(parent).expect("create include directory");
        }
        fs::write(&header_path, generated.as_bytes()).expect("write generated cadf.h");
    }

    let committed = fs::read_to_string(&header_path).unwrap_or_else(|err| {
        panic!(
            "failed to read committed header {}: {err}. Run with CADF_UPDATE_HEADER=1 to generate.",
            header_path.display()
        )
    });

    let committed = committed.replace("\r\n", "\n");
    let generated = generated.replace("\r\n", "\n");

    assert_eq!(
        committed, generated,
        "crates/cadf-ffi/include/cadf.h has drifted from cbindgen output; regenerate with CADF_UPDATE_HEADER=1"
    );
}
