#!/usr/bin/env python3
"""Download official CMSIS-SVD files into `configs/svd/<family>/`.

Sources:
  - STM32 F1/F4/G4: https://github.com/cmsis-svd/cmsis-svd-data
  - ESP32 RISC-V:   https://github.com/espressif/svd

Uses only the Python 3 standard library.
"""

from __future__ import annotations

import argparse
import sys
import urllib.error
import urllib.request
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SVD_ROOT = REPO_ROOT / "configs" / "svd"

STMICRO_BASE = "https://raw.githubusercontent.com/cmsis-svd/cmsis-svd-data/main/data/STMicro"
ESPRESSIF_BASE = "https://raw.githubusercontent.com/espressif/svd/main/svd"

# (family, local_stem, upstream_url)
CATALOG: list[tuple[str, str, str]] = [
    # STM32F1 (6)
    ("stm32f1", "stm32f100", f"{STMICRO_BASE}/STM32F100xx.svd"),
    ("stm32f1", "stm32f101", f"{STMICRO_BASE}/STM32F101xx.svd"),
    ("stm32f1", "stm32f102", f"{STMICRO_BASE}/STM32F102xx.svd"),
    ("stm32f1", "stm32f103", f"{STMICRO_BASE}/STM32F103xx.svd"),
    ("stm32f1", "stm32f105", f"{STMICRO_BASE}/STM32F105xx.svd"),
    ("stm32f1", "stm32f107", f"{STMICRO_BASE}/STM32F107xx.svd"),
    # STM32F4 (11)
    ("stm32f4", "stm32f401", f"{STMICRO_BASE}/STM32F401.svd"),
    ("stm32f4", "stm32f405", f"{STMICRO_BASE}/STM32F405.svd"),
    ("stm32f4", "stm32f407", f"{STMICRO_BASE}/STM32F407.svd"),
    ("stm32f4", "stm32f410", f"{STMICRO_BASE}/STM32F410.svd"),
    ("stm32f4", "stm32f411", f"{STMICRO_BASE}/STM32F411.svd"),
    ("stm32f4", "stm32f412", f"{STMICRO_BASE}/STM32F412.svd"),
    ("stm32f4", "stm32f413", f"{STMICRO_BASE}/STM32F413.svd"),
    ("stm32f4", "stm32f427", f"{STMICRO_BASE}/STM32F427.svd"),
    ("stm32f4", "stm32f429", f"{STMICRO_BASE}/STM32F429.svd"),
    ("stm32f4", "stm32f446", f"{STMICRO_BASE}/STM32F446.svd"),
    ("stm32f4", "stm32f469", f"{STMICRO_BASE}/STM32F469.svd"),
    # STM32G4 (9)
    ("stm32g4", "stm32g431", f"{STMICRO_BASE}/STM32G431xx.svd"),
    ("stm32g4", "stm32g441", f"{STMICRO_BASE}/STM32G441xx.svd"),
    ("stm32g4", "stm32g471", f"{STMICRO_BASE}/STM32G471xx.svd"),
    ("stm32g4", "stm32g473", f"{STMICRO_BASE}/STM32G473xx.svd"),
    ("stm32g4", "stm32g474", f"{STMICRO_BASE}/STM32G474xx.svd"),
    ("stm32g4", "stm32g483", f"{STMICRO_BASE}/STM32G483xx.svd"),
    ("stm32g4", "stm32g484", f"{STMICRO_BASE}/STM32G484xx.svd"),
    ("stm32g4", "stm32g491", f"{STMICRO_BASE}/STM32G491xx.svd"),
    ("stm32g4", "stm32g4a1", f"{STMICRO_BASE}/STM32G4A1xx.svd"),
    # ESP32 RISC-V (5)
    ("esp32", "esp32c2", f"{ESPRESSIF_BASE}/esp32c2.svd"),
    ("esp32", "esp32c3", f"{ESPRESSIF_BASE}/esp32c3.svd"),
    ("esp32", "esp32c6", f"{ESPRESSIF_BASE}/esp32c6.svd"),
    ("esp32", "esp32h2", f"{ESPRESSIF_BASE}/esp32h2.svd"),
    ("esp32", "esp32p4", f"{ESPRESSIF_BASE}/esp32p4.svd"),
]

# Tracked representative SVDs committed to Git for tests and core verification.
CORE_STEMS = {"stm32f103", "stm32f407", "stm32g431", "esp32c3", "esp32c6"}


def download(url: str, dest: Path) -> None:
    req = urllib.request.Request(url, headers={"User-Agent": "rsemu-fetch-svds/1.0"})
    with urllib.request.urlopen(req, timeout=60) as resp:
        data = resp.read()
    dest.parent.mkdir(parents=True, exist_ok=True)
    tmp = dest.with_suffix(dest.suffix + ".tmp")
    tmp.write_bytes(data)
    tmp.replace(dest)


def main() -> int:
    parser = argparse.ArgumentParser(description="Fetch official SVD files into configs/svd/")
    parser.add_argument(
        "--family",
        choices=["stm32f1", "stm32f4", "stm32g4", "esp32", "all"],
        default="all",
        help="Target chip family (default: all)",
    )
    parser.add_argument(
        "--core",
        action="store_true",
        help="Only download the 5 tracked representative core SVDs",
    )
    parser.add_argument(
        "--list",
        action="store_true",
        help="List all cataloged SVDs without downloading",
    )
    parser.add_argument(
        "--force",
        action="store_true",
        help="Re-download files even if they already exist locally",
    )
    args = parser.parse_args()

    selected = [
        entry
        for entry in CATALOG
        if (args.core and entry[1] in CORE_STEMS)
        or (not args.core and (args.family == "all" or entry[0] == args.family))
    ]

    if args.list:
        for family, stem, url in selected:
            mark = " [core]" if stem in CORE_STEMS else ""
            print(f"{family}/{stem}.svd{mark} <- {url}")
        print(f"Total: {len(selected)}")
        return 0

    failed = 0
    for family, stem, url in selected:
        dest = SVD_ROOT / family / f"{stem}.svd"
        if dest.exists() and not args.force:
            print(f"SKIP {family}/{stem}.svd (exists, {dest.stat().st_size} bytes)")
            continue
        try:
            print(f"GET  {family}/{stem}.svd <- {url}")
            download(url, dest)
            print(f"OK   {family}/{stem}.svd ({dest.stat().st_size} bytes)")
        except (urllib.error.URLError, TimeoutError, OSError) as exc:
            print(f"FAIL {family}/{stem}.svd: {exc}", file=sys.stderr)
            failed += 1

    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
