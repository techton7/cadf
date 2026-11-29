//! Compiled C99 & C++17 ABI harness runner and 4-fixture FFI round-trip verification.

use std::ffi::CString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use cadf::{diff_containers_semantic, verify_container, Limits, SemanticDiffOptions, SliceSource};
use cadf_ffi::*;

fn find_static_lib() -> PathBuf {
    // Locate the `cadf-ffi` staticlib (`libcadf_ffi.a` on Unix/GNU, `cadf_ffi.lib` on MSVC).
    let lib_name = if cfg!(target_env = "msvc") {
        "cadf_ffi.lib"
    } else {
        "libcadf_ffi.a"
    };
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("target")
        });
    let debug_lib = target_dir.join("debug").join(lib_name);
    if debug_lib.exists() {
        return debug_lib;
    }
    let release_lib = target_dir.join("release").join(lib_name);
    if release_lib.exists() {
        return release_lib;
    }
    // Build staticlib on demand if `cargo test` was invoked before `cargo build -p cadf-ffi`.
    let status = Command::new("cargo")
        .args(["build", "-p", "cadf-ffi"])
        .env("CARGO_TARGET_DIR", &target_dir)
        .status()
        .expect("failed to run cargo build -p cadf-ffi");
    assert!(status.success(), "cargo build -p cadf-ffi failed");
    assert!(
        debug_lib.exists(),
        "expected staticlib at {}",
        debug_lib.display()
    );
    debug_lib
}

fn configure_clang_link_args(cmd: &mut Command) {
    #[cfg(target_env = "msvc")]
    {
        // Match Rust's dynamic CRT (`/MD`) on Windows MSVC, allow Clang+newer MSVC STL on runners,
        // suppress conflicting static CRT defaultlibs, and link required Win32 system libs.
        cmd.args([
            "-fms-runtime-lib=dll",
            "-D_ALLOW_COMPILER_AND_STL_VERSION_MISMATCH",
            "-Wl,/NODEFAULTLIB:libcmt.lib",
            "-Wl,/NODEFAULTLIB:libucrt.lib",
            "-lmsvcrt",
            "-lucrt",
            "-lvcruntime",
            "-lws2_32",
            "-luserenv",
            "-lbcrypt",
            "-lntdll",
            "-ladvapi32",
            "-lkernel32",
            "-lsynchronization",
            "-llegacy_stdio_definitions",
        ]);
    }
    #[cfg(not(target_env = "msvc"))]
    {
        cmd.arg("-lm");
    }
    #[cfg(target_os = "linux")]
    {
        cmd.args(["-lpthread", "-ldl"]);
    }
}

#[test]
fn compiled_c99_abi_harness_passes() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let include_dir = crate_dir.join("include");
    let src = crate_dir.join("tests").join("abi_c99.c");
    let static_lib = find_static_lib();
    let out_dir = std::env::temp_dir().join("cadf-ffi-abi-tests");
    fs::create_dir_all(&out_dir).expect("create temp dir");
    let bin = out_dir.join(if cfg!(windows) {
        "abi_c99.exe"
    } else {
        "abi_c99"
    });
    let tmp_cadf = out_dir.join("abi_c99_roundtrip.cadf");

    let mut cmd = Command::new("clang");
    cmd.args(["-std=c99", "-Wall", "-Wextra", "-Werror"])
        .arg("-I")
        .arg(&include_dir)
        .arg(&src)
        .arg(&static_lib)
        .arg("-o")
        .arg(&bin);
    configure_clang_link_args(&mut cmd);

    let compile = cmd.output().expect("failed to invoke clang");
    assert!(
        compile.status.success(),
        "clang C99 compilation failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&compile.stdout),
        String::from_utf8_lossy(&compile.stderr)
    );

    let run = Command::new(&bin)
        .arg(&tmp_cadf)
        .output()
        .expect("failed to run abi_c99 binary");
    assert!(
        run.status.success(),
        "abi_c99 failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn compiled_cpp17_abi_harness_passes() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let include_dir = crate_dir.join("include");
    let src = crate_dir.join("tests").join("abi_cpp17.cpp");
    let static_lib = find_static_lib();
    let out_dir = std::env::temp_dir().join("cadf-ffi-abi-tests");
    fs::create_dir_all(&out_dir).expect("create temp dir");
    let bin = out_dir.join(if cfg!(windows) {
        "abi_cpp17.exe"
    } else {
        "abi_cpp17"
    });

    let mut cmd = Command::new("clang++");
    cmd.args(["-std=c++17", "-Wall", "-Wextra", "-Werror"])
        .arg("-I")
        .arg(&include_dir)
        .arg(&src)
        .arg(&static_lib)
        .arg("-o")
        .arg(&bin);
    configure_clang_link_args(&mut cmd);

    let compile = cmd.output().expect("failed to invoke clang++");
    assert!(
        compile.status.success(),
        "clang++ C++17 compilation failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&compile.stdout),
        String::from_utf8_lossy(&compile.stderr)
    );

    let run = Command::new(&bin)
        .output()
        .expect("failed to run abi_cpp17 binary");
    assert!(
        run.status.success(),
        "abi_cpp17 failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

unsafe fn reconstruct_via_ffi(src_path: &Path, dst_path: &Path) -> (usize, usize) {
    let c_src = CString::new(src_path.to_str().unwrap()).unwrap();
    let c_dst = CString::new(dst_path.to_str().unwrap()).unwrap();

    let mut src_doc: *mut CadfDoc = std::ptr::null_mut();
    assert_eq!(
        unsafe { cadf_doc_open_path(c_src.as_ptr(), std::ptr::null(), &mut src_doc) },
        CadfStatus::CadfOk
    );

    let mut dst_doc: *mut CadfDoc = std::ptr::null_mut();
    assert_eq!(unsafe { cadf_doc_new(&mut dst_doc) }, CadfStatus::CadfOk);

    // 1. Metadata
    let mut meta = std::mem::MaybeUninit::<CadfMetadata>::zeroed();
    assert_eq!(
        unsafe { cadf_doc_get_metadata(src_doc, meta.as_mut_ptr()) },
        CadfStatus::CadfOk
    );
    let meta = unsafe { meta.assume_init() };
    assert_eq!(
        unsafe { cadf_doc_set_metadata(dst_doc, &meta) },
        CadfStatus::CadfOk
    );

    // 2. All 5 core symbol tables
    for i in 0..unsafe { cadf_doc_linetype_count(src_doc) } {
        let mut info = std::mem::MaybeUninit::<CadfLinetypeInfo>::zeroed();
        assert_eq!(
            unsafe { cadf_doc_get_linetype(src_doc, i, info.as_mut_ptr()) },
            CadfStatus::CadfOk
        );
        assert_eq!(
            unsafe { cadf_doc_upsert_linetype(dst_doc, info.as_ptr()) },
            CadfStatus::CadfOk
        );
    }
    for i in 0..unsafe { cadf_doc_layer_count(src_doc) } {
        let mut info = std::mem::MaybeUninit::<CadfLayerInfo>::zeroed();
        assert_eq!(
            unsafe { cadf_doc_get_layer(src_doc, i, info.as_mut_ptr()) },
            CadfStatus::CadfOk
        );
        assert_eq!(
            unsafe { cadf_doc_upsert_layer(dst_doc, info.as_ptr()) },
            CadfStatus::CadfOk
        );
    }
    for i in 0..unsafe { cadf_doc_text_style_count(src_doc) } {
        let mut info = std::mem::MaybeUninit::<CadfTextStyleInfo>::zeroed();
        assert_eq!(
            unsafe { cadf_doc_get_text_style(src_doc, i, info.as_mut_ptr()) },
            CadfStatus::CadfOk
        );
        assert_eq!(
            unsafe { cadf_doc_upsert_text_style(dst_doc, info.as_ptr()) },
            CadfStatus::CadfOk
        );
    }
    for i in 0..unsafe { cadf_doc_block_def_count(src_doc) } {
        let mut info = std::mem::MaybeUninit::<CadfBlockDefInfo>::zeroed();
        assert_eq!(
            unsafe { cadf_doc_get_block_def(src_doc, i, info.as_mut_ptr()) },
            CadfStatus::CadfOk
        );
        assert_eq!(
            unsafe { cadf_doc_upsert_block_def(dst_doc, info.as_ptr()) },
            CadfStatus::CadfOk
        );
    }
    for i in 0..unsafe { cadf_doc_layout_count(src_doc) } {
        let mut info = std::mem::MaybeUninit::<CadfLayoutInfo>::zeroed();
        assert_eq!(
            unsafe { cadf_doc_get_layout(src_doc, i, info.as_mut_ptr()) },
            CadfStatus::CadfOk
        );
        assert_eq!(
            unsafe { cadf_doc_upsert_layout(dst_doc, info.as_ptr()) },
            CadfStatus::CadfOk
        );
    }

    // 3. Spaces & all 12 core entity kinds via cursor pull -> SoA push
    let space_count = unsafe { cadf_doc_space_count(src_doc) };
    let mut total_entities = 0usize;
    for si in 0..space_count {
        let mut sp = std::mem::MaybeUninit::<CadfSpaceInfo>::zeroed();
        assert_eq!(
            unsafe { cadf_doc_get_space(src_doc, si, sp.as_mut_ptr()) },
            CadfStatus::CadfOk
        );
        let sp = unsafe { sp.assume_init() };
        let mut reader: *mut CadfSpaceReader = std::ptr::null_mut();
        assert_eq!(
            unsafe { cadf_doc_read_space_begin(src_doc, sp.space_id, 64, &mut reader) },
            CadfStatus::CadfOk
        );
        loop {
            let mut batch: *mut CadfReadBatchView = std::ptr::null_mut();
            assert_eq!(
                unsafe { cadf_space_reader_next_batch(reader, &mut batch) },
                CadfStatus::CadfOk
            );
            if batch.is_null() {
                break;
            }
            let b = unsafe { &*batch };
            total_entities += b.total_count;
            assert_eq!(
                unsafe { cadf_doc_push_points(dst_doc, sp.space_id, &b.points) },
                CadfStatus::CadfOk
            );
            assert_eq!(
                unsafe { cadf_doc_push_lines(dst_doc, sp.space_id, &b.lines) },
                CadfStatus::CadfOk
            );
            assert_eq!(
                unsafe { cadf_doc_push_circles(dst_doc, sp.space_id, &b.circles) },
                CadfStatus::CadfOk
            );
            assert_eq!(
                unsafe { cadf_doc_push_arcs(dst_doc, sp.space_id, &b.arcs) },
                CadfStatus::CadfOk
            );
            assert_eq!(
                unsafe { cadf_doc_push_ellipses(dst_doc, sp.space_id, &b.ellipses) },
                CadfStatus::CadfOk
            );
            assert_eq!(
                unsafe { cadf_doc_push_polylines(dst_doc, sp.space_id, &b.polylines3d) },
                CadfStatus::CadfOk
            );
            assert_eq!(
                unsafe { cadf_doc_push_lwpolylines(dst_doc, sp.space_id, &b.lwpolylines) },
                CadfStatus::CadfOk
            );
            assert_eq!(
                unsafe { cadf_doc_push_splines(dst_doc, sp.space_id, &b.splines) },
                CadfStatus::CadfOk
            );
            assert_eq!(
                unsafe { cadf_doc_push_hatches(dst_doc, sp.space_id, &b.hatches) },
                CadfStatus::CadfOk
            );
            assert_eq!(
                unsafe { cadf_doc_push_texts(dst_doc, sp.space_id, &b.texts) },
                CadfStatus::CadfOk
            );
            assert_eq!(
                unsafe { cadf_doc_push_mtexts(dst_doc, sp.space_id, &b.mtexts) },
                CadfStatus::CadfOk
            );
            assert_eq!(
                unsafe { cadf_doc_push_block_inserts(dst_doc, sp.space_id, &b.block_inserts) },
                CadfStatus::CadfOk
            );
            unsafe { cadf_read_batch_free(batch) };
        }
        unsafe { cadf_space_reader_free(reader) };
    }

    // 4. D2 Sidecar export -> import (extensions, custom entities, records, blobs, metadata.properties)
    let mut sidecar: *mut CadfByteBuffer = std::ptr::null_mut();
    assert_eq!(
        unsafe { cadf_doc_export_sidecar_bytes(src_doc, &mut sidecar) },
        CadfStatus::CadfOk
    );
    let sc_len = unsafe { cadf_byte_buffer_len(sidecar) };
    assert_eq!(
        unsafe { cadf_doc_import_sidecar_bytes(dst_doc, cadf_byte_buffer_data(sidecar), sc_len) },
        CadfStatus::CadfOk
    );
    unsafe { cadf_byte_buffer_free(sidecar) };

    // 5. Save reconstructed doc
    assert_eq!(
        unsafe { cadf_doc_save_path(dst_doc, c_dst.as_ptr(), std::ptr::null()) },
        CadfStatus::CadfOk
    );

    unsafe {
        cadf_doc_free(dst_doc);
        cadf_doc_free(src_doc);
    }
    (total_entities, sc_len)
}

#[test]
fn four_fixture_ffi_roundtrip_passes_verify_and_semantic_diff() {
    let fixture_dir = Path::new("/tmp/cadf-p2-fixtures");
    if !fixture_dir.exists() {
        eprintln!("skipping 4-fixture FFI round-trip: /tmp/cadf-p2-fixtures not present");
        return;
    }

    let out_dir = Path::new("/tmp/cadf-p2-s2-check");
    fs::create_dir_all(out_dir).expect("create /tmp/cadf-p2-s2-check");

    let fixtures = [
        "01_core_12_entities_7_tables.cadf",
        "02_tilted_ocs_units_unicode.cadf",
        "03_extensions_custom_records.cadf",
        "04_dxf_dwg_interop_imported.cadf",
    ];

    let diff_opts = SemanticDiffOptions {
        tol: 1e-12,
        ignore_metadata_timestamps: false,
        ignore_unreferenced_tables: false,
    };

    for name in fixtures {
        let src_path = fixture_dir.join(name);
        let dst_path = out_dir.join(name);
        let (entity_count, sidecar_bytes) = unsafe { reconstruct_via_ffi(&src_path, &dst_path) };

        let orig_bytes = fs::read(&src_path).expect("read original fixture");
        let rt_bytes = fs::read(&dst_path).expect("read round-tripped fixture");

        let verify = verify_container(&SliceSource::new(&rt_bytes), Limits::default());
        assert!(
            verify.ok && verify.issues.is_empty(),
            "verify_container failed for {name}: {:?}",
            verify.issues
        );

        let diff = diff_containers_semantic(&orig_bytes, &rt_bytes, &Limits::default(), &diff_opts)
            .expect("semantic diff failed");
        assert!(
            diff.entries.is_empty(),
            "semantic diff found differences for {name}: {:?}",
            diff.entries
        );

        println!(
            "fixture {name}: entities={entity_count} sidecar_bytes={sidecar_bytes} verify=0_issues semantic_diff(tol=1e-12)=0_diffs"
        );
    }
}
