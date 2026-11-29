#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""4-Host Automated CADF Round-Trip Regression Verification Driver."""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

DEFAULT_HOSTS = [
    "macos_autocad",
    "macos_bricscad",
    "win_autocad",
    "win_bricscad",
]


def run_cmd(cmd: list[str]) -> dict[str, Any]:
    t0 = time.monotonic()
    proc = subprocess.run(cmd, capture_output=True, text=True)
    elapsed_ms = round((time.monotonic() - t0) * 1000.0, 2)
    return {
        "cmd": cmd,
        "exit_code": proc.returncode,
        "elapsed_ms": elapsed_ms,
        "stdout": proc.stdout.strip(),
        "stderr": proc.stderr.strip(),
    }


def discover_fixtures(fixtures_dir: Path) -> list[Path]:
    return sorted(p for p in fixtures_dir.glob("*.cadf") if p.is_file())


def verify_outputs(
    cadf_cli: str,
    fixtures: list[Path],
    out_dir: Path,
    hosts: list[str],
    tol: float,
) -> dict[str, Any]:
    results: list[dict[str, Any]] = []
    passed = 0
    failed = 0
    missing = 0

    for host in hosts:
        host_dir = out_dir / host
        for fixture in fixtures:
            candidate = host_dir / fixture.name
            entry: dict[str, Any] = {
                "host": host,
                "fixture": fixture.name,
                "expected_path": str(fixture),
                "output_path": str(candidate),
            }
            if not candidate.is_file():
                entry["status"] = "missing"
                missing += 1
                failed += 1
                results.append(entry)
                continue

            verify_res = run_cmd([cadf_cli, "verify", str(candidate)])
            diff_res = run_cmd(
                [
                    cadf_cli,
                    "diff",
                    "--semantic",
                    "--tol",
                    f"{tol:g}",
                    "--ignore-unreferenced-tables",
                    str(fixture),
                    str(candidate),
                ]
            )
            ok = verify_res["exit_code"] == 0 and diff_res["exit_code"] == 0
            entry["status"] = "pass" if ok else "fail"
            entry["verify"] = verify_res
            entry["diff"] = diff_res
            if ok:
                passed += 1
            else:
                failed += 1
            results.append(entry)

    return {
        "total": len(results),
        "passed": passed,
        "failed": failed,
        "missing": missing,
        "results": results,
    }


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Verify 4-host CADF round-trip outputs with cadf verify and semantic diff."
    )
    parser.add_argument(
        "--tier",
        required=True,
        choices=["golden", "10k", "50k", "100k"],
        help="Regression fixture tier.",
    )
    parser.add_argument(
        "--cadf-cli",
        default="cadf",
        help="Path to the cadf CLI binary (default: cadf).",
    )
    parser.add_argument(
        "--fixtures-dir",
        required=True,
        type=Path,
        help="Directory containing input .cadf fixture files.",
    )
    parser.add_argument(
        "--out-dir",
        required=True,
        type=Path,
        help="Root output directory containing per-host subdirectories.",
    )
    parser.add_argument(
        "--hosts",
        default=",".join(DEFAULT_HOSTS),
        help="Comma-separated host directory names (default: macos_autocad,macos_bricscad,win_autocad,win_bricscad).",
    )
    parser.add_argument(
        "--tol",
        type=float,
        default=1e-9,
        help="Floating-point tolerance passed to cadf diff --semantic (default: 1e-9).",
    )
    parser.add_argument(
        "--verify-only",
        action="store_true",
        help="Verify existing host output files under --out-dir without launching CAD hosts.",
    )
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    hosts = [h.strip() for h in args.hosts.split(",") if h.strip()]

    if not args.fixtures_dir.is_dir():
        print(f"ERROR: fixtures directory does not exist: {args.fixtures_dir}", file=sys.stderr)
        return 2

    fixtures = discover_fixtures(args.fixtures_dir)
    if not fixtures:
        print(f"ERROR: no .cadf fixtures found in: {args.fixtures_dir}", file=sys.stderr)
        return 2

    if not args.verify_only:
        print(
            "NOTE: Host execution is orchestrated by host-specific harness scripts; "
            "pass --verify-only to validate produced host outputs.",
            file=sys.stderr,
        )

    summary = verify_outputs(
        cadf_cli=args.cadf_cli,
        fixtures=fixtures,
        out_dir=args.out_dir,
        hosts=hosts,
        tol=args.tol,
    )
    report = {
        "tier": args.tier,
        "tol": args.tol,
        "hosts": hosts,
        "fixtures": [f.name for f in fixtures],
        **summary,
    }

    args.out_dir.mkdir(parents=True, exist_ok=True)
    report_path = args.out_dir / f"regression_report_{args.tier}.json"
    report_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, indent=2))
    return 0 if summary["failed"] == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
