#!/usr/bin/env python3
"""Cross-platform zero-toolchain firmware regression runner for rsemu (Windows / macOS / Linux).

Reads per-vendor test definitions from firmware-tests/manifests/*.json and executes stripped
prebuilt ELFs under firmware-tests/prebuilt/<vendor>/<soc>/ via target/release/examples/fw_runner[.exe].
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Iterable

IS_WINDOWS = os.name == "nt"
EXE_SUFFIX = ".exe" if IS_WINDOWS else ""

FW_ROOT = Path(__file__).resolve().parent
REPO_ROOT = FW_ROOT.parent
MANIFESTS_DIR = FW_ROOT / "manifests"
FW_RUNNER = REPO_ROOT / "target" / "release" / "examples" / f"fw_runner{EXE_SUFFIX}"


def load_manifests() -> dict[Path, dict]:
    if not MANIFESTS_DIR.is_dir():
        sys.exit(f"ERROR: manifests directory not found at {MANIFESTS_DIR}")
    paths = sorted(MANIFESTS_DIR.glob("*.json"))
    if not paths:
        sys.exit(f"ERROR: no *.json manifests found in {MANIFESTS_DIR}")
    loaded: dict[Path, dict] = {}
    for p in paths:
        data = json.loads(p.read_text(encoding="utf-8"))
        suite_default = data.get("suite") or p.stem
        for c in data.get("cases", []):
            c.setdefault("suite", suite_default)
        loaded[p] = data
    return loaded


def find_tool(names: Iterable[str], search_roots: Iterable[Path]) -> Path | None:
    for name in names:
        hit = shutil.which(name)
        if hit:
            return Path(hit)
    for root in search_roots:
        if not root.exists():
            continue
        for name in names:
            target = name if (not IS_WINDOWS or name.endswith(".exe")) else f"{name}.exe"
            try:
                for match in root.rglob(target):
                    if match.is_file():
                        return match
            except OSError:
                continue
    return None


def default_search_roots(kind: str) -> list[Path]:
    home = Path.home()
    if IS_WINDOWS:
        local_appdata = Path(os.environ.get("LOCALAPPDATA", ""))
        if kind == "arm":
            return [
                Path(r"C:\ArmToolchain"),
                Path(r"C:\Program Files (x86)\Arm GNU Toolchain"),
                Path(r"C:\Program Files\Arm GNU Toolchain"),
                local_appdata / "Microsoft" / "WinGet" / "Packages",
            ]
        if kind == "riscv32":
            return [Path(r"C:\Espressif\tools"), home / ".espressif" / "tools"]
        if kind == "xtensa":
            return [
                home / ".rustup" / "toolchains" / "esp",
                Path(r"C:\Espressif\tools"),
                home / ".espressif" / "tools",
            ]
        if kind == "build":
            return [
                Path(r"C:\Tools\cmake"),
                Path(r"C:\Tools\ninja"),
                Path(r"C:\Espressif\tools"),
                Path(r"C:\Program Files\CMake\bin"),
                local_appdata / "Microsoft" / "WinGet" / "Packages",
            ]
    else:
        if kind == "arm":
            return [
                Path("/opt/homebrew/bin"),
                Path("/usr/local/bin"),
                Path("/usr/bin"),
                home / "opt",
            ]
        if kind == "riscv32":
            return [home / ".espressif" / "tools", Path("/opt/espressif/tools")]
        if kind == "xtensa":
            return [
                home / ".rustup" / "toolchains" / "esp",
                home / ".espressif" / "tools",
                Path("/opt/espressif/tools"),
            ]
        if kind == "build":
            return [Path("/opt/homebrew/bin"), Path("/usr/local/bin"), Path("/usr/bin")]
    return []


def get_strip_tool(arch: str) -> Path | None:
    if arch == "arm":
        return find_tool(["arm-none-eabi-strip"], default_search_roots("arm"))
    if arch == "riscv32":
        return find_tool(["riscv32-esp-elf-strip"], default_search_roots("riscv32"))
    if arch == "xtensa":
        return find_tool(
            ["xtensa-esp32s3-elf-strip", "xtensa-esp-elf-strip"],
            default_search_roots("xtensa"),
        )
    return None


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest().lower()


def get_field(text: str, key: str) -> str:
    m = re.search(rf"^{re.escape(key)}=(.*)$", text, re.MULTILINE)
    return m.group(1).strip() if m else ""


def run_cmd(cmd: list[str], cwd: Path | None = None, env: dict[str, str] | None = None) -> int:
    proc = subprocess.run(cmd, cwd=cwd, env=env)
    return proc.returncode


def rebuild_sources(selected_cases: list[dict], idf_path: str, idf_tools_path: str) -> None:
    print("=== Rebuilding selected firmware sources ===")
    seen: set[str] = set()
    source_dirs: list[str] = []
    for c in selected_cases:
        sd = c.get("source_dir")
        if not sd:
            continue
        if sd not in seen:
            seen.add(sd)
            source_dirs.append(sd)

    arm_gcc = find_tool(["arm-none-eabi-gcc"], default_search_roots("arm"))
    cmake_exe = find_tool(["cmake"], default_search_roots("build"))
    ninja_exe = find_tool(["ninja"], default_search_roots("build"))

    for src_rel in source_dirs:
        src_abs = FW_ROOT / src_rel
        base = Path(src_rel).name
        if base.startswith("hal-stm32") or base in {
            "hal-esp32c2",
            "hal-esp32c3",
            "hal-esp32c5",
            "hal-esp32c6",
            "hal-esp32c61",
            "hal-esp32h2",
            "hal-esp32p4",
            "esp32c3-wifi-net",
        }:
            print(f"Building Rust crate {src_rel}...")
            rc = run_cmd(["cargo", "build", "--release"], cwd=src_abs)
            if rc != 0:
                sys.exit(f"BUILD FAILED: {src_rel}")
        elif base == "hal-esp32s3":
            print(f"Building Xtensa Rust crate {src_rel}...")
            rc = run_cmd(["cargo", "+esp", "build", "--release"], cwd=src_abs)
            if rc != 0:
                sys.exit(f"BUILD FAILED: {src_rel}")
        elif base.startswith("cube-stm32"):
            if not arm_gcc or not cmake_exe or not ninja_exe:
                sys.exit(f"ERROR: Missing arm-none-eabi-gcc / cmake / ninja for {src_rel}")
            bld = src_abs / "build"
            print(f"Building STM32Cube project {src_rel}...")
            cfg_cmd = [
                str(cmake_exe),
                "-S",
                str(src_abs),
                "-B",
                str(bld),
                "-G",
                "Ninja",
                f"-DCMAKE_MAKE_PROGRAM={ninja_exe}",
                f"-DARM_TOOLCHAIN_BIN={arm_gcc.parent}",
            ]
            rc = run_cmd(cfg_cmd)
            if rc == 0:
                rc = run_cmd([str(cmake_exe), "--build", str(bld)])
            if rc != 0:
                sys.exit(f"BUILD FAILED: {src_rel}")
        elif base.startswith("idf-esp32"):
            chip = base[len("idf-") :]
            print(f"Building ESP-IDF project {src_rel} ({chip})...")
            if IS_WINDOWS:
                cmdline = (
                    f'set "IDF_TOOLS_PATH={idf_tools_path}" && '
                    f'call "{idf_path}\\export.bat" >nul 2>&1 && '
                    f'cd /d "{src_abs}" && '
                    f"idf.py set-target {chip} && idf.py build"
                )
                rc = subprocess.run(cmdline, shell=True).returncode
            else:
                export_sh = Path(idf_path) / "export.sh"
                env = os.environ.copy()
                if idf_tools_path:
                    env["IDF_TOOLS_PATH"] = idf_tools_path
                shell_cmd = (
                    f". {shlex.quote(str(export_sh))} >/dev/null 2>&1 && "
                    f"cd {shlex.quote(str(src_abs))} && "
                    f"idf.py set-target {shlex.quote(chip)} && idf.py build"
                )
                rc = subprocess.run(["bash", "-c", shell_cmd], env=env).returncode
            if rc != 0:
                sys.exit(f"BUILD FAILED: {src_rel}")
        else:
            print(f"SKIP rebuild for unknown project layout: {src_rel}")


def sync_prebuilt(manifests: dict[Path, dict], selected_cases: list[tuple[Path, dict]]) -> None:
    print("=== Syncing stripped prebuilt ELFs & manifest hashes ===")
    strip_cache: dict[str, Path | None] = {}
    dirty_paths: set[Path] = set()
    for manifest_path, c in selected_cases:
        if not c.get("build_output"):
            continue
        src_bin = FW_ROOT / c["build_output"]
        dst_bin = FW_ROOT / c["prebuilt"]
        if not src_bin.exists():
            print(f"WARN: build_output missing for {c['id']}: {src_bin}")
            continue
        dst_bin.parent.mkdir(parents=True, exist_ok=True)
        arch = c["strip_arch"]
        if arch not in strip_cache:
            strip_cache[arch] = get_strip_tool(arch)
        strip_exe = strip_cache[arch]
        if not strip_exe:
            sys.exit(f"ERROR: strip tool missing for arch '{arch}' ({c['id']})")
        shutil.copy2(src_bin, dst_bin)
        rc = run_cmd([str(strip_exe), "--strip-debug", str(dst_bin)])
        if rc != 0:
            sys.exit(f"ERROR: strip failed for {c['id']}")
        digest = sha256_file(dst_bin)
        c["sha256"] = digest
        dirty_paths.add(manifest_path)
        print(f"Synced {c['id']} -> {c['prebuilt']} (sha256={digest[:12]})")

    for manifest_path in sorted(dirty_paths):
        with manifest_path.open("w", encoding="utf-8", newline="\n") as f:
            f.write(json.dumps(manifests[manifest_path], indent=2, ensure_ascii=False) + "\n")
        print(f"Updated {manifest_path}")


def build_runner(backend: str) -> None:
    print(f"=== Building fw_runner ({backend}) ===")
    cmd = ["cargo", "build", "-p", "rsemu-soc", "--example", "fw_runner", "--release"]
    if backend == "unicorn":
        cmd.extend(["--features", "unicorn"])
    rc = run_cmd(cmd, cwd=REPO_ROOT)
    if rc != 0:
        sys.exit(rc)


def print_table(rows: list[tuple[str, str, str, str, str, str, str]]) -> None:
    headers = ("Test", "Soc", "Status", "Insns", "VirtUs", "CpuHz", "Detail")
    widths = [len(h) for h in headers]
    for r in rows:
        for i in range(6):
            widths[i] = max(widths[i], len(r[i]))
    fmt = "  ".join(f"{{:<{w}}}" for w in widths[:6]) + "  {}"
    print(fmt.format(*headers))
    print(fmt.format(*("-" * w for w in widths[:6]), "------"))
    for r in rows:
        detail = r[6].replace("\r", " ").replace("\n", " ")
        if len(detail) > 100:
            detail = detail[:97] + "..."
        print(fmt.format(*r[:6], detail))


def main() -> int:
    default_idf_path = os.environ.get(
        "IDF_PATH",
        r"C:\Espressif\frameworks\esp-idf" if IS_WINDOWS else str(Path.home() / "esp" / "esp-idf"),
    )
    default_idf_tools = os.environ.get(
        "IDF_TOOLS_PATH",
        r"C:\Espressif" if IS_WINDOWS else str(Path.home() / ".espressif"),
    )

    manifests = load_manifests()
    available_suites = sorted({c["suite"] for m in manifests.values() for c in m.get("cases", [])})

    parser = argparse.ArgumentParser(
        description="Cross-platform zero-toolchain firmware regression runner for rsemu."
    )
    parser.add_argument("--suite", choices=("all", *available_suites), default="all")
    parser.add_argument("--filter", dest="filter_re", default="", help="Regex matched against id or soc.")
    parser.add_argument("--backend", choices=("interp", "unicorn"), default="interp")
    parser.add_argument("--include-blocked", action="store_true", help="Execute blocked cases and report XFAIL.")
    parser.add_argument("--verify-hash", action="store_true", help="Verify SHA256 of prebuilt ELFs.")
    parser.add_argument("--build-runner", action="store_true", help="Build fw_runner if missing.")
    parser.add_argument("--rebuild", action="store_true", help="Rebuild source projects then sync prebuilt/.")
    parser.add_argument("--sync-prebuilt", action="store_true", help="Copy/strip build outputs into prebuilt/.")
    parser.add_argument("--idf-path", default=default_idf_path)
    parser.add_argument("--idf-tools-path", default=default_idf_tools)
    args = parser.parse_args()

    filter_pat = re.compile(args.filter_re) if args.filter_re else None

    selected_pairs = [
        (mpath, c)
        for mpath, m in manifests.items()
        for c in m.get("cases", [])
        if (args.suite == "all" or c["suite"] == args.suite)
        and (filter_pat is None or filter_pat.search(c["id"]) or filter_pat.search(c["soc"]))
    ]
    selected = [c for _, c in selected_pairs]
    if not selected:
        print(f"No test cases matched (suite={args.suite}, filter={args.filter_re!r}).")
        return 0

    if args.rebuild:
        rebuild_sources(selected, args.idf_path, args.idf_tools_path)
        sync_prebuilt(manifests, selected_pairs)
    elif args.sync_prebuilt:
        sync_prebuilt(manifests, selected_pairs)

    if not FW_RUNNER.exists() and args.build_runner:
        build_runner(args.backend)
    if not FW_RUNNER.exists():
        sys.exit(
            f"ERROR: fw_runner not found at {FW_RUNNER}\n"
            "Pass --build-runner or build with: "
            "cargo build -p rsemu-soc --example fw_runner --release"
        )

    rows: list[tuple[str, str, str, str, str, str, str]] = []
    pass_count = 0
    fail_count = 0
    blocked_count = 0
    hash_err_count = 0

    for c in selected:
        cid = c["id"]
        soc = c["soc"]
        is_blocked = c.get("status") == "blocked"
        issue_label = c.get("issue") or "blocked"
        bin_path = FW_ROOT / c["prebuilt"]

        if is_blocked and not args.include_blocked:
            blocked_count += 1
            rows.append((cid, soc, f"BLOCKED({issue_label})", "-", "-", "-", "Skipped (pass --include-blocked to run)"))
            continue

        if not bin_path.exists():
            fail_count += 1
            rows.append((cid, soc, "MISSING", "-", "-", "-", f"Missing {c['prebuilt']}"))
            continue

        if args.verify_hash:
            actual = sha256_file(bin_path)
            expected = c["sha256"].lower()
            if actual != expected:
                hash_err_count += 1
                fail_count += 1
                rows.append((cid, soc, "HASH_ERR", "-", "-", "-", f"expected={expected[:12]} actual={actual[:12]}"))
                continue

        cmd = [str(FW_RUNNER), "--soc", soc, "--bin", str(bin_path), "--backend", args.backend, *c["args"]]
        proc = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace")
        raw = proc.stdout or ""

        if proc.returncode != 0:
            first_line = next((ln.strip() for ln in raw.splitlines() if ln.strip()), f"exit {proc.returncode}")
            if is_blocked:
                blocked_count += 1
                rows.append((cid, soc, f"XFAIL({issue_label})", "-", "-", "-", first_line))
            else:
                fail_count += 1
                rows.append((cid, soc, "ERROR", "-", "-", "-", first_line))
            continue

        stop = get_field(raw, "stop_reason")
        insns = get_field(raw, "insns")
        virt_us = get_field(raw, "virtual_time_us")
        cpu_hz = get_field(raw, "cpu_hz")
        uart = get_field(raw, "uart_tx_utf8")
        pc = get_field(raw, "pc")
        expect = c["expect"]
        mb_addr = (expect.get("mailbox_addr") or "").lower()
        mem = get_field(raw, f"mem_{mb_addr}") if mb_addr else ""
        ssd_ready = get_field(raw, "ssd1306_frame_ready")
        st_ready = get_field(raw, "st7789_frame_ready")
        spi_tx_len = get_field(raw, "spi_tx_len")

        ok = True
        reasons: list[str] = []

        if "Fault" in stop:
            ok = False
            reasons.append(stop)
        if expect.get("uart") and expect["uart"] not in uart:
            ok = False
            reasons.append(f"uart='{uart}'")
        if expect.get("uart_contains_pass") and "PASS" not in uart:
            ok = False
            reasons.append("uart_no_pass")

        mb_prefix = (expect.get("mailbox_prefix") or "").lower()
        if mb_addr and mb_prefix == "feca":
            if len(mem) < 8 or mem[4:8].lower() != "feca":
                ok = False
                reasons.append(f"mem='{mem[:8]}'")
        elif mb_addr and mb_prefix:
            if not mem.lower().startswith(mb_prefix):
                ok = False
                reasons.append(f"mem='{mem[:8]}'")

        if expect.get("ssd1306") and ssd_ready != "true":
            ok = False
            reasons.append(f"ssd1306={ssd_ready}")
        if expect.get("st7789") and st_ready != "true":
            ok = False
            reasons.append(f"st7789={st_ready}")
        min_spi = expect.get("min_spi_tx_len")
        if min_spi is not None:
            try:
                actual_spi = int(spi_tx_len or "0")
            except ValueError:
                actual_spi = 0
            if actual_spi < int(min_spi):
                ok = False
                reasons.append(f"spi_tx_len={actual_spi}<{min_spi}")

        if ok:
            pass_count += 1
            rows.append((cid, soc, "PASS", insns, virt_us, cpu_hz, uart))
        elif is_blocked:
            blocked_count += 1
            rows.append((cid, soc, f"XFAIL({issue_label})", insns, virt_us, cpu_hz, f"stop={stop} pc={pc} " + "; ".join(reasons)))
        else:
            fail_count += 1
            rows.append((cid, soc, "FAIL", insns, virt_us, cpu_hz, "; ".join(reasons)))

    hash_note = f", HASH_ERR={hash_err_count}" if args.verify_hash else ""
    print()
    print(
        f"=== rsemu Firmware Test Summary "
        f"(suite={args.suite}, backend={args.backend}, PASS={pass_count}, FAIL={fail_count}, "
        f"BLOCKED={blocked_count}{hash_note}, TOTAL={len(selected)}) ==="
    )
    print_table(rows)
    return 1 if fail_count > 0 else 0


if __name__ == "__main__":
    raise SystemExit(main())
