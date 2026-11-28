//! Zero-dependency CADF v0.1 conformance CLI (`cadf verify`, `doctor`, `inspect`, `diff`).

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::env;
use std::process::ExitCode;

use cadf::{
    diff_containers, doctor_container, inspect_container, verify_container, FileSource, Limits,
};

fn print_usage() {
    eprintln!("Usage:");
    eprintln!("  cadf verify <file.cadf>");
    eprintln!("  cadf doctor <file.cadf>");
    eprintln!("  cadf inspect <file.cadf>");
    eprintln!("  cadf diff <a.cadf> <b.cadf>");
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

fn cmd_diff(args: &[String]) -> ExitCode {
    if args.len() != 4 {
        eprintln!("error: `cadf diff` expects exactly 2 file arguments");
        print_usage();
        return ExitCode::from(2);
    }
    let path_a = &args[2];
    let path_b = &args[3];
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
