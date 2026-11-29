//! Zero-dependency CADF v0.1 conformance CLI (`cadf verify`, `doctor`, `inspect`, `diff`).

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::env;
use std::process::ExitCode;

use cadf::{
    diff_containers, diff_sources_semantic, doctor_container, inspect_container, verify_container,
    FileSource, Limits, SemanticDiffOptions,
};

fn print_usage() {
    eprintln!("Usage:");
    eprintln!("  cadf verify <file.cadf>");
    eprintln!("  cadf doctor <file.cadf>");
    eprintln!("  cadf inspect <file.cadf>");
    eprintln!(
        "  cadf diff [--semantic] [--tol <eps>] [--ignore-unreferenced-tables] <a.cadf> <b.cadf>"
    );
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    let Some(subcommand) = args.get(1).map(String::as_str) else {
        print_usage();
        return ExitCode::from(2);
    };

    match subcommand {
        "-h" | "--help" | "help" => {
            print_usage();
            ExitCode::SUCCESS
        }
        "verify" => cmd_verify(&args),
        "doctor" => cmd_doctor(&args),
        "inspect" => cmd_inspect(&args),
        "diff" => cmd_diff(&args),
        other => {
            eprintln!("error: unknown subcommand '{other}'");
            print_usage();
            ExitCode::from(2)
        }
    }
}

fn cmd_verify(args: &[String]) -> ExitCode {
    if args.len() != 3 {
        eprintln!("error: `cadf verify` expects exactly 1 file argument");
        print_usage();
        return ExitCode::from(2);
    }
    let path = &args[2];
    let source = match FileSource::open(path) {
        Ok(src) => src,
        Err(err) => {
            eprintln!("error: failed to open '{path}': {err}");
            return ExitCode::from(2);
        }
    };
    let report = verify_container(&source, Limits::default());
    print!("{}", report.format_text());
    if report.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn cmd_doctor(args: &[String]) -> ExitCode {
    if args.len() != 3 {
        eprintln!("error: `cadf doctor` expects exactly 1 file argument");
        print_usage();
        return ExitCode::from(2);
    }
    let path = &args[2];
    let source = match FileSource::open(path) {
        Ok(src) => src,
        Err(err) => {
            eprintln!("error: failed to open '{path}': {err}");
            return ExitCode::from(2);
        }
    };
    let report = doctor_container(&source, Limits::default());
    print!("{}", report.format_text());
    if report.healthy {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn cmd_inspect(args: &[String]) -> ExitCode {
    if args.len() != 3 {
        eprintln!("error: `cadf inspect` expects exactly 1 file argument");
        print_usage();
        return ExitCode::from(2);
    }
    let path = &args[2];
    let source = match FileSource::open(path) {
        Ok(src) => src,
        Err(err) => {
            eprintln!("error: failed to open '{path}': {err}");
            return ExitCode::from(2);
        }
    };
    match inspect_container(&source, Limits::default()) {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: failed to inspect '{path}': {err}");
            ExitCode::from(1)
        }
    }
}

fn parse_tol(raw: &str) -> Result<f64, String> {
    let val: f64 = raw
        .parse()
        .map_err(|_| format!("invalid --tol value '{raw}': expected finite non-negative float"))?;
    if !val.is_finite() || val < 0.0 {
        return Err(format!(
            "invalid --tol value '{raw}': must be finite and >= 0"
        ));
    }
    Ok(val)
}

fn cmd_diff(args: &[String]) -> ExitCode {
    let mut semantic = false;
    let mut tol_opt: Option<f64> = None;
    let mut ignore_unreferenced_tables = false;
    let mut files: Vec<&str> = Vec::new();

    let mut idx = 2;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if arg == "--semantic" {
            semantic = true;
        } else if arg == "--ignore-unreferenced-tables" {
            ignore_unreferenced_tables = true;
        } else if arg == "--tol" {
            idx += 1;
            let Some(raw) = args.get(idx).map(String::as_str) else {
                eprintln!("error: --tol requires a floating-point value");
                print_usage();
                return ExitCode::from(2);
            };
            match parse_tol(raw) {
                Ok(v) => tol_opt = Some(v),
                Err(msg) => {
                    eprintln!("error: {msg}");
                    return ExitCode::from(2);
                }
            }
        } else if let Some(raw) = arg.strip_prefix("--tol=") {
            match parse_tol(raw) {
                Ok(v) => tol_opt = Some(v),
                Err(msg) => {
                    eprintln!("error: {msg}");
                    return ExitCode::from(2);
                }
            }
        } else if arg.starts_with('-') {
            eprintln!("error: unknown option '{arg}' for `cadf diff`");
            print_usage();
            return ExitCode::from(2);
        } else {
            files.push(arg);
        }
        idx += 1;
    }

    if !semantic && (tol_opt.is_some() || ignore_unreferenced_tables) {
        eprintln!("error: --tol and --ignore-unreferenced-tables require --semantic");
        print_usage();
        return ExitCode::from(2);
    }

    if files.len() != 2 {
        eprintln!("error: `cadf diff` expects exactly 2 file arguments");
        print_usage();
        return ExitCode::from(2);
    }

    let path_a = files[0];
    let path_b = files[1];
    let src_a = match FileSource::open(path_a) {
        Ok(src) => src,
        Err(err) => {
            eprintln!("error: failed to open '{path_a}': {err}");
            return ExitCode::from(2);
        }
    };
    let src_b = match FileSource::open(path_b) {
        Ok(src) => src,
        Err(err) => {
            eprintln!("error: failed to open '{path_b}': {err}");
            return ExitCode::from(2);
        }
    };

    if semantic {
        let mut options = SemanticDiffOptions {
            ignore_unreferenced_tables,
            ..SemanticDiffOptions::default()
        };
        if let Some(tol) = tol_opt {
            options.tol = tol;
        }
        match diff_sources_semantic(&src_a, &src_b, &Limits::default(), &options) {
            Ok(report) => {
                print!("{}", report.format_text());
                if report.is_empty() {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(1)
                }
            }
            Err(err) => {
                eprintln!("error: semantic diff failed: {err}");
                ExitCode::from(2)
            }
        }
    } else {
        match diff_containers(&src_a, &src_b, Limits::default()) {
            Ok(report) => {
                print!("{}", report.format_text());
                if report.identical {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(1)
                }
            }
            Err(err) => {
                eprintln!("error: diff failed: {err}");
                ExitCode::from(2)
            }
        }
    }
}
