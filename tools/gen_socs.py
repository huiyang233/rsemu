#!/usr/bin/env python3
"""Deterministic SoC JSON manifest generator for rsemu.

Generates:
  - All STM32F1, STM32F4, and STM32G4 chips from `stm32-metapac` in Cargo's registry cache.
  - All 8 ESP32 RISC-V chips (C2, C3, C5, C6, C61, H2, P4, S31) from `esp32*` PACs,
    `esp-hal`, and `esp-rom-sys` in Cargo's registry cache.

Uses only the Python 3 standard library.
"""

from __future__ import annotations

import glob
import json
import os
import re
import sys
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
SOC_DIR = REPO_ROOT / "configs" / "soc"


def find_registry_dir() -> Path:
    pattern = os.path.expanduser("~/.cargo/registry/src/*")
    matches = sorted(glob.glob(pattern))
    if not matches:
        raise RuntimeError("No Cargo registry source directory found under ~/.cargo/registry/src/")
    return Path(matches[0])


def find_crate_dir(reg: Path, prefix: str) -> Path:
    matches = sorted(reg.glob(f"{prefix}-*"))
    if not matches:
        raise RuntimeError(f"Crate matching '{prefix}-*' not found in {reg}")
    return matches[-1]


def hex_u64(val: int) -> str:
    return f"0x{val:08X}"


def coalesce_regions(regions: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Coalesce contiguous same-kind regions and avoid overlaps."""
    if not regions:
        return []
    ordered = sorted(regions, key=lambda r: (r["address"], -r["size"]))
    out: list[dict[str, Any]] = []
    for r in ordered:
        start = r["address"]
        end = start + r["size"]
        if out and out[-1]["kind"] == r["kind"]:
            prev = out[-1]
            prev_end = prev["address"] + prev["size"]
            if start <= prev_end:
                if end > prev_end:
                    prev["size"] = end - prev["address"]
                continue
        if out:
            prev_end = out[-1]["address"] + out[-1]["size"]
            if start < prev_end:
                start = prev_end
                if start >= end:
                    continue
        out.append({
            "name": r["name"],
            "kind": r["kind"],
            "address": start,
            "size": end - start,
        })
    return out


def parse_stm32_memory(meta_text: str) -> list[dict[str, Any]]:
    regions: list[dict[str, Any]] = []
    pattern = re.compile(
        r'MemoryRegion\s*\{\s*'
        r'name:\s*"([^"]+)",\s*'
        r'kind:\s*MemoryRegionKind::(\w+),\s*'
        r'address:\s*(0x[0-9a-fA-F]+|\d+),\s*'
        r'size:\s*(\d+),',
        re.S,
    )
    for m in pattern.finditer(meta_text):
        name, kind, addr_s, size_s = m.groups()
        addr = int(addr_s, 0)
        size = int(size_s, 0)
        if kind in ("Flash", "Ram") and size > 0:
            regions.append({
                "name": name,
                "kind": kind,
                "address": addr,
                "size": size,
            })
    return coalesce_regions(regions)


def parse_stm32_interrupts(shared_text: str) -> dict[str, int]:
    irqs: dict[str, int] = {}
    m = re.search(r"static INTERRUPTS:.*?=\s*&\[(.*?)\];", shared_text, re.S)
    if not m:
        return irqs
    block = m.group(1)
    for entry in re.finditer(r'Interrupt\s*\{\s*name:\s*"([^"]+)",\s*number:\s*(\d+),?\s*\}', block, re.S):
        irqs[entry.group(1)] = int(entry.group(2))
    return irqs


def parse_stm32_peripherals(shared_text: str) -> list[dict[str, Any]]:
    periphs: list[dict[str, Any]] = []
    m = re.search(r"static PERIPHERALS:.*?=\s*&\[(.*?)\];\s*pub\(crate\) static INTERRUPTS:", shared_text, re.S)
    if not m:
        return periphs
    block = m.group(1)
    # Split cleanly on top-level `Peripheral {`
    parts = re.split(r"\n    Peripheral\s*\{", "\n" + block)
    for part in parts[1:]:
        nm = re.search(r'name:\s*"([^"]+)"', part)
        am = re.search(r"address:\s*(0x[0-9a-fA-F]+|\d+)", part)
        if not nm or not am:
            continue
        name = nm.group(1)
        addr = int(am.group(1), 0)
        bm = re.search(r'bus_clock:\s*"([^"]+)"', part)
        bus = bm.group(1).lower() if bm else "pclk1"
        vm = re.search(r'kind:\s*"([^"]+)",\s*version:\s*"([^"]+)"', part, re.S)
        kind = vm.group(1) if vm else ""
        ver = vm.group(2) if vm else ""
        periphs.append({
            "name": name,
            "address": addr,
            "bus": bus,
            "kind": kind,
            "version": ver,
        })
    return periphs


def lookup_irq(irqs: dict[str, int], *candidates: str) -> int | None:
    for c in candidates:
        if c in irqs:
            return irqs[c]
    return None


def map_stm32_peripheral(
    family: str,
    p: dict[str, Any],
    irqs: dict[str, int],
    hsi_hz: int,
    hse_hz: int,
) -> dict[str, Any] | None:
    name = p["name"]
    addr = p["address"]
    bus = p["bus"] if p["bus"] in ("pclk1", "pclk2", "hclk", "cpu") else "pclk1"
    kind = p["kind"]

    if name == "RCC":
        return {
            "name": "RCC",
            "ip": f"stm32.rcc.{family}",
            "base": hex_u64(addr),
            "size": "0x400",
            "clock_domain": "hclk",
            "params": {"hsi_hz": str(hsi_hz), "hse_hz": str(hse_hz)},
        }
    if name == "PWR":
        csr_off = "0x14" if family == "g4" else "0x04"
        return {
            "name": "PWR",
            "ip": "stm32.pwr",
            "base": hex_u64(addr),
            "size": "0x400",
            "params": {"csr_offset": csr_off},
        }
    if name == "FLASH":
        return {
            "name": "FLASH",
            "ip": "stm32.flash",
            "base": hex_u64(addr),
            "size": "0x400",
        }
    if name == "EXTI":
        return {
            "name": "EXTI",
            "ip": "stm32.exti",
            "base": hex_u64(addr),
            "size": "0x400",
        }
    if re.fullmatch(r"GPIO[A-K]", name):
        ip = "stm32.gpio.v1" if family == "f1" else "stm32.gpio.v2"
        return {
            "name": name,
            "ip": ip,
            "base": hex_u64(addr),
            "size": "0x400",
            "params": {"port": name[-1]},
        }
    if re.fullmatch(r"(USART|UART|LPUART)\d+", name):
        ip = "stm32.usart.v2" if family == "g4" else "stm32.usart.v1"
        irq = lookup_irq(irqs, name)
        entry: dict[str, Any] = {
            "name": name,
            "ip": ip,
            "base": hex_u64(addr),
            "size": "0x400",
            "clock_domain": bus,
        }
        if irq is not None:
            entry["irq"] = irq
        return entry
    if re.fullmatch(r"SPI\d+", name):
        ip = "stm32.spi.v2" if family == "g4" else "stm32.spi.v1"
        irq = lookup_irq(irqs, name)
        entry = {
            "name": name,
            "ip": ip,
            "base": hex_u64(addr),
            "size": "0x400",
            "clock_domain": bus,
        }
        if irq is not None:
            entry["irq"] = irq
        return entry
    if re.fullmatch(r"I2C\d+", name):
        ip = "stm32.i2c.v2" if family == "g4" else "stm32.i2c.v1"
        irq = lookup_irq(irqs, f"{name}_EV", name)
        entry = {
            "name": name,
            "ip": ip,
            "base": hex_u64(addr),
            "size": "0x400",
            "clock_domain": bus,
        }
        if irq is not None:
            entry["irq"] = irq
        return entry
    if re.fullmatch(r"TIM\d+", name) and kind == "timer":
        tim_num = name[3:]
        irq = lookup_irq(
            irqs,
            name,
            f"{name}_UP",
            f"{name}_DAC",
            f"{name}_DACUNDER",
            f"{name}_UP_TIM10",
            f"{name}_UP_TIM16",
            f"{name}_BRK_TIM9",
            f"{name}_TRG_COM_TIM11",
            f"{name}_BRK_TIM12",
            f"{name}_UP_TIM13",
            f"{name}_TRG_COM_TIM14",
            f"{name}_BRK_TIM15",
            f"{name}_TRG_COM_TIM17",
            f"{name}_DAC1",
            f"{name}_DAC2",
            f"TIM1_BRK_TIM{tim_num}",
            f"TIM1_UP_TIM{tim_num}",
            f"TIM1_TRG_COM_TIM{tim_num}",
            f"TIM8_BRK_TIM{tim_num}",
            f"TIM8_UP_TIM{tim_num}",
            f"TIM8_TRG_COM_TIM{tim_num}",
        )
        entry = {
            "name": name,
            "ip": "stm32.tim",
            "base": hex_u64(addr),
            "size": "0x400",
            "clock_domain": bus,
        }
        if irq is not None:
            entry["irq"] = irq
        return entry
    if name in ("DMA1", "DMA2"):
        if family == "f4":
            stream_irqs = [lookup_irq(irqs, f"{name}_STREAM{i}") for i in range(8)]
            return {
                "name": name,
                "ip": "stm32.dma.v2",
                "base": hex_u64(addr),
                "size": "0x400",
                "clock_domain": "hclk",
                "irqs": stream_irqs,
            }
        ch_irqs = [lookup_irq(irqs, f"{name}_CHANNEL{i}") for i in range(1, 8)]
        return {
            "name": name,
            "ip": "stm32.dma.v1",
            "base": hex_u64(addr),
            "size": "0x400",
            "clock_domain": "hclk",
            "irqs": ch_irqs,
        }
    if re.fullmatch(r"ADC\d+", name) and kind == "adc":
        # G4 places ADC1/2 at 0x5000_0000 and 0x5000_0100; F1/F4 use 0x400 stride.
        size = "0x100" if family == "g4" else "0x400"
        irq = lookup_irq(irqs, name, "ADC1_2", "ADC", "ADC1_2_3", "ADC1_2")
        entry = {
            "name": name,
            "ip": "stm32.adc",
            "base": hex_u64(addr),
            "size": size,
            "clock_domain": bus,
        }
        if irq is not None:
            entry["irq"] = irq
        return entry
    if name == "RTC":
        return {
            "name": "RTC",
            "ip": "stm32.rtc",
            "base": hex_u64(addr),
            "size": "0x400",
        }
    if name == "USB_OTG_FS" and family == "f4":
        irq = lookup_irq(irqs, "OTG_FS")
        entry = {
            "name": "USB_OTG_FS",
            "ip": "stm32.otg_fs",
            "base": hex_u64(addr),
            "size": "0x40000",
        }
        if irq is not None:
            entry["irq"] = irq
        return entry
    return None


def prune_overlaps(periphs: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Trim or drop overlapping MMIO windows deterministically (keeps first on exact base match)."""
    ordered = sorted(periphs, key=lambda p: (int(p["base"], 16), p["name"]))
    kept: list[dict[str, Any]] = []
    for p in ordered:
        start = int(p["base"], 16)
        size = int(p["size"], 16)
        if kept:
            prev = kept[-1]
            p_start = int(prev["base"], 16)
            p_end = p_start + int(prev["size"], 16)
            if start == p_start:
                continue
            if start < p_end:
                new_size = start - p_start
                if new_size >= 0x40:
                    prev["size"] = f"0x{new_size:x}"
                else:
                    continue
        kept.append({**p, "base": hex_u64(start), "size": f"0x{size:x}"})
    return kept


def stm32_svd_path(fam_key: str, chip_id: str) -> str | None:
    """Map an STM32 chip ID (e.g. stm32f407vg, stm32f417ig) to its family SVD relative path."""
    sub = chip_id[:9]  # e.g. stm32f103, stm32f407, stm32g431
    aliases = {
        "stm32f415": "stm32f405",
        "stm32f417": "stm32f407",
        "stm32f423": "stm32f413",
        "stm32f437": "stm32f427",
        "stm32f439": "stm32f429",
        "stm32f479": "stm32f469",
    }
    stem = aliases.get(sub, sub)
    known = {
        "stm32f100", "stm32f101", "stm32f102", "stm32f103", "stm32f105", "stm32f107",
        "stm32f401", "stm32f405", "stm32f407", "stm32f410", "stm32f411", "stm32f412",
        "stm32f413", "stm32f427", "stm32f429", "stm32f446", "stm32f469",
        "stm32g431", "stm32g441", "stm32g471", "stm32g473", "stm32g474", "stm32g483",
        "stm32g484", "stm32g491", "stm32g4a1",
    }
    if stem in known:
        return f"{fam_key}/{stem}.svd"
    return None


def generate_stm32_families(metapac_dir: Path) -> dict[str, int]:
    chips_dir = metapac_dir / "src" / "chips"
    counts = {"stm32f1": 0, "stm32f4": 0, "stm32g4": 0}
    shared_cache: dict[str, tuple[dict[str, int], list[dict[str, Any]]]] = {}

    for fam_key, fam_short, cpu_profile, hsi_hz, hse_hz in [
        ("stm32f1", "f1", "cortex_m3", 8_000_000, 8_000_000),
        ("stm32f4", "f4", "cortex_m4", 16_000_000, 8_000_000),
        ("stm32g4", "g4", "cortex_m4", 16_000_000, 8_000_000),
    ]:
        out_dir = SOC_DIR / fam_key
        out_dir.mkdir(parents=True, exist_ok=True)
        for chip_dir in sorted(chips_dir.glob(f"{fam_key}*")):
            if not chip_dir.is_dir():
                continue
            meta_file = chip_dir / "metadata.rs"
            if not meta_file.exists():
                continue
            meta_text = meta_file.read_text(encoding="utf-8")
            inc = re.search(r'include!\("\.\./([^"]+)"\);', meta_text)
            if not inc:
                continue
            shared_name = inc.group(1)
            if shared_name not in shared_cache:
                shared_text = (chips_dir / shared_name).read_text(encoding="utf-8")
                shared_cache[shared_name] = (
                    parse_stm32_interrupts(shared_text),
                    parse_stm32_peripherals(shared_text),
                )
            irqs, raw_periphs = shared_cache[shared_name]
            raw_regions = parse_stm32_memory(meta_text)
            mem_entries = []
            has_flash = False
            flash_base = 0x0800_0000
            flash_size = 0
            for r in raw_regions:
                is_flash = r["kind"] == "Flash"
                if is_flash and r["address"] == 0x0800_0000:
                    has_flash = True
                    flash_base = r["address"]
                    flash_size = r["size"]
                mem_entries.append({
                    "name": r["name"],
                    "start": hex_u64(r["address"]),
                    "size": f"0x{r['size']:X}",
                    "writable": not is_flash,
                    "executable": True,
                })

            initial_words: list[dict[str, str]] = []
            if fam_short == "f4":
                # RM0090 §39.1/§39.2: System Memory read-only UID (0x1FFF7A10..0x1FFF7A1B),
                # Flash size in KB (0x1FFF7A22), VREFINT_CAL (0x1FFF7A2A), TS_CAL1/2 (0x1FFF7A2C..2F).
                mem_entries.append({
                    "name": "SYSTEM_MEM",
                    "start": "0x1FFF7A10",
                    "size": "0xF0",
                    "writable": False,
                    "executable": False,
                })
                flash_kb = (flash_size // 1024) if flash_size > 0 else 512
                initial_words = [
                    {"addr": "0x1FFF7A10", "value": "0x31323334"},
                    {"addr": "0x1FFF7A14", "value": "0x35363738"},
                    {"addr": "0x1FFF7A18", "value": "0x39303132"},
                    {"addr": "0x1FFF7A20", "value": f"0x{(flash_kb & 0xFFFF):04X}0000"},
                    {"addr": "0x1FFF7A28", "value": "0x05E60000"},
                    {"addr": "0x1FFF7A2C", "value": "0x04C403AF"},
                ]

            periphs: list[dict[str, Any]] = []
            for rp in raw_periphs:
                mapped = map_stm32_peripheral(fam_short, rp, irqs, hsi_hz, hse_hz)
                if mapped is not None:
                    periphs.append(mapped)
            periphs = prune_overlaps(periphs)

            aliases = []
            if has_flash:
                aliases.append({
                    "alias_start": "0x00000000",
                    "size": f"0x{flash_size:X}",
                    "target_start": hex_u64(flash_base),
                })

            bitbands = []
            if fam_short in ("f1", "f4"):
                bitbands = [
                    {
                        "alias_start": "0x22000000",
                        "alias_end": "0x24000000",
                        "target_base": "0x20000000",
                    },
                    {
                        "alias_start": "0x42000000",
                        "alias_end": "0x44000000",
                        "target_base": "0x40000000",
                    },
                ]

            nm = re.search(r'name:\s*"([^"]+)"', meta_text)
            pretty_name = nm.group(1) if nm else chip_dir.name.upper()
            chip_id = chip_dir.name
            manifest = {
                "id": chip_id,
                "name": pretty_name,
                "arch": "arm_m",
                "cpu_profile": cpu_profile,
                "intc": "arm_nvic",
                "entry_addr": hex_u64(flash_base),
                "cpu_clock_domain": "cpu",
                "default_clocks": {
                    "cpu": hsi_hz,
                    "hclk": hsi_hz,
                    "sysclk": hsi_hz,
                    "pclk1": hsi_hz,
                    "pclk2": hsi_hz,
                },
                "memory_regions": mem_entries,
                "aliases": aliases,
                "bitbands": bitbands,
                "fallback_ranges": [{"start": "0x40000000", "end": "0x60000000"}],
                "peripherals": periphs,
            }
            svd_rel = stm32_svd_path(fam_key, chip_id)
            if svd_rel is not None:
                manifest["svd_file"] = svd_rel
            if initial_words:
                manifest["initial_words"] = initial_words
            (out_dir / f"{chip_id}.json").write_text(
                json.dumps(manifest, indent=2) + "\n", encoding="utf-8"
            )
            counts[fam_key] += 1
    return counts


def parse_esp32_interrupt_indices(pac_lib: str) -> dict[str, int]:
    """Parse interrupt source indices from `pub static __INTERRUPTS: [Vector; N] = [...]`."""
    m = re.search(r"pub static __INTERRUPTS:.*?=\s*\[(.*?)\];", pac_lib, re.S)
    if not m:
        return {}
    body = m.group(1)
    indices: dict[str, int] = {}
    idx = 0
    for em in re.finditer(r"Vector\s*\{\s*(_reserved:\s*\d+|_handler:\s*(\w+)),?\s*\}", body, re.S):
        handler = em.group(2)
        if handler:
            indices[handler] = idx
        idx += 1
    return indices


def parse_esp32_pac_bases(pac_lib: str) -> dict[str, int]:
    bases: dict[str, int] = {}
    for m in re.finditer(r"pub type (\w+) = crate::Periph<[^>]+,\s*(0x[0-9a-fA-F_]+)>", pac_lib):
        bases[m.group(1)] = int(m.group(2).replace("_", ""), 16)
    return bases


def parse_esp32_rom_stubs(rom_ld_dir: Path) -> list[dict[str, str]]:
    want = {
        "ets_delay_us": "delay_us",
        "ets_update_cpu_frequency": "ret_zero",
        "rtc_get_reset_reason": "reset_reason",
        "rom_i2c_readReg": "ret_zero",
        "rom_i2c_readReg_Mask": "ret_0xff",
        "rom_i2c_writeReg": "ret_zero",
        "rom_i2c_writeReg_Mask": "ret_zero",
        "__udivmoddi4": "udivmoddi4",
        "__udivdi3": "udivdi3",
        "__umoddi3": "umoddi3",
        "__udivsi3": "udivsi3",
        "__umodsi3": "umodsi3",
        "__divsi3": "divsi3",
        "__modsi3": "modsi3",
        "memset": "memset",
        "memcpy": "memcpy",
        "memmove": "memmove",
        "memcmp": "memcmp",
    }
    found: dict[str, str] = {}
    if not rom_ld_dir.exists():
        return []
    for ld_file in sorted(rom_ld_dir.glob("*.ld")):
        text = ld_file.read_text(encoding="utf-8", errors="ignore")
        for sym, kind in want.items():
            if sym in found:
                continue
            m = re.search(
                rf"^\s*(?:PROVIDE\s*\(\s*)?{re.escape(sym)}\s*=\s*(0x[0-9a-fA-F]+)\s*(?:\)\s*)?;",
                text,
                re.M,
            )
            if m:
                found[sym] = m.group(1)
    stubs = [{"addr": addr, "kind": want[sym]} for sym, addr in sorted(found.items())]
    return stubs


def esp32_memory_regions(chip: str) -> list[dict[str, Any]]:
    # Non-overlapping memory maps derived from esp-hal-1.2.3/ld/<chip>/memory.x
    # covering full DRAM/IRAM, ROM/IROM/DROM, IROM_MASK (for Mask ROM stubs), and RTC RAM.
    maps: dict[str, list[dict[str, Any]]] = {
        "esp32c2": [
            {"name": "DROM", "start": "0x3C000000", "size": "0x400000", "writable": False, "executable": True},
            {"name": "DRAM", "start": "0x3FCA0000", "size": "0x40000", "writable": True, "executable": False},
            {"name": "IROM_MASK", "start": "0x40000000", "size": "0x90000", "writable": False, "executable": True},
            {"name": "IRAM", "start": "0x4037C000", "size": "0x44000", "writable": True, "executable": True},
            {"name": "IROM", "start": "0x42000000", "size": "0x400000", "writable": False, "executable": True},
        ],
        "esp32c3": [
            {"name": "DROM", "start": "0x3C000000", "size": "0x400000", "writable": False, "executable": True},
            {"name": "DRAM", "start": "0x3FC80000", "size": "0x60000", "writable": True, "executable": False},
            {"name": "IROM_MASK", "start": "0x40000000", "size": "0x60000", "writable": False, "executable": True},
            {"name": "IRAM", "start": "0x4037C000", "size": "0x64000", "writable": True, "executable": True},
            {"name": "IROM", "start": "0x42000000", "size": "0x400000", "writable": False, "executable": True},
            {"name": "RTC_FAST", "start": "0x50000000", "size": "0x2000", "writable": True, "executable": True},
        ],
        "esp32c5": [
            {"name": "IROM_MASK", "start": "0x40000000", "size": "0x40000", "writable": False, "executable": True},
            {"name": "RAM", "start": "0x40800000", "size": "0x60000", "writable": True, "executable": True},
            {"name": "ROM", "start": "0x42000000", "size": "0x400000", "writable": False, "executable": True},
            {"name": "RTC_FAST", "start": "0x50000000", "size": "0x4000", "writable": True, "executable": True},
        ],
        "esp32c6": [
            {"name": "IROM_MASK", "start": "0x40000000", "size": "0x50000", "writable": False, "executable": True},
            {"name": "RAM", "start": "0x40800000", "size": "0x80000", "writable": True, "executable": True},
            {"name": "ROM", "start": "0x42000000", "size": "0x400000", "writable": False, "executable": True},
            {"name": "RTC_FAST", "start": "0x50000000", "size": "0x4000", "writable": True, "executable": True},
        ],
        "esp32c61": [
            {"name": "IROM_MASK", "start": "0x40000000", "size": "0x40000", "writable": False, "executable": True},
            {"name": "RAM", "start": "0x40800000", "size": "0x50000", "writable": True, "executable": True},
            {"name": "ROM", "start": "0x42000000", "size": "0x400000", "writable": False, "executable": True},
        ],
        "esp32h2": [
            {"name": "IROM_MASK", "start": "0x40000000", "size": "0x20000", "writable": False, "executable": True},
            {"name": "RAM", "start": "0x40800000", "size": "0x50000", "writable": True, "executable": True},
            {"name": "ROM", "start": "0x42000000", "size": "0x400000", "writable": False, "executable": True},
            {"name": "RTC_FAST", "start": "0x50000000", "size": "0x4000", "writable": True, "executable": True},
        ],
        "esp32p4": [
            {"name": "ROM", "start": "0x40000000", "size": "0x400000", "writable": False, "executable": True},
            {"name": "IROM_MASK", "start": "0x4FC00000", "size": "0x40000", "writable": False, "executable": True},
            {"name": "RAM", "start": "0x4FF00000", "size": "0xC0000", "writable": True, "executable": True},
            {"name": "RTC_FAST", "start": "0x50108000", "size": "0x8000", "writable": True, "executable": True},
        ],
        "esp32s31": [
            {"name": "RTC_FAST", "start": "0x2E000000", "size": "0x8000", "writable": True, "executable": True},
            {"name": "RAM", "start": "0x2F000000", "size": "0x80000", "writable": True, "executable": True},
            {"name": "IROM_MASK", "start": "0x2F800000", "size": "0x40000", "writable": False, "executable": True},
            {"name": "ROM", "start": "0x40000000", "size": "0x400000", "writable": False, "executable": True},
        ],
    }
    return maps[chip]


def generate_esp32_riscv(reg: Path, rom_sys_dir: Path) -> int:
    specs = [
        # (id, name, cpu_profile, intc, default_cpu_hz, default_apb_hz, xtal_mhz, pcr_sysclk_off, efuse_words, entry_addr, fb_ranges)
        ("esp32c2", "ESP32-C2", "rv32imc", "esp32c3_int_matrix", 120_000_000, 40_000_000, 40, 0x110, {"word_0x048": "0x00010000"}, "0x40380000", [("0x60000000", "0x60100000")]),
        ("esp32c3", "ESP32-C3", "rv32imc", "esp32c3_int_matrix", 160_000_000, 80_000_000, 40, 0x110, {"word_0x050": "0x000C0000"}, "0x40380000", [("0x60000000", "0x60100000")]),
        ("esp32c5", "ESP32-C5", "rv32imac", "esp32_clic", 240_000_000, 80_000_000, 40, 0x110, {"word_0x04C": "0x00000001"}, "0x40800000", [("0x60000000", "0x60100000")]),
        ("esp32c6", "ESP32-C6", "rv32imac", "esp32_plic", 160_000_000, 80_000_000, 40, 0x110, {}, "0x40800000", [("0x60000000", "0x60100000")]),
        ("esp32c61", "ESP32-C61", "rv32imac", "esp32_clic", 160_000_000, 80_000_000, 40, 0x110, {}, "0x40800000", [("0x60000000", "0x60100000")]),
        ("esp32h2", "ESP32-H2", "rv32imac", "esp32_plic", 96_000_000, 32_000_000, 32, 0x10C, {}, "0x40800000", [("0x60000000", "0x60100000")]),
        ("esp32p4", "ESP32-P4", "rv32imafc", "esp32_clic", 360_000_000, 80_000_000, 40, 0x110, {}, "0x4FF00000", [("0x50000000", "0x50200000")]),
        ("esp32s31", "ESP32-S31", "rv32imac", "esp32_clic", 320_000_000, 80_000_000, 40, 0x110, {}, "0x2F000000", [("0x20000000", "0x20900000")]),
    ]

    out_dir = SOC_DIR / "esp32"
    out_dir.mkdir(parents=True, exist_ok=True)
    count = 0

    for (chip_id, pretty, cpu_profile, intc, cpu_hz, apb_hz, xtal_mhz, pcr_off, efuse_words, entry_addr, fb_ranges) in specs:
        pac_dir = find_crate_dir(reg, chip_id)
        pac_lib = (pac_dir / "src" / "lib.rs").read_text(encoding="utf-8", errors="ignore")
        bases = parse_esp32_pac_bases(pac_lib)
        irqs = parse_esp32_interrupt_indices(pac_lib)

        intc_base = bases.get("INTERRUPT_CORE0")
        intc_ctrl_base = bases.get("PLIC_MX") if intc == "esp32_plic" else bases.get("CLIC")

        periphs: list[dict[str, Any]] = []

        def add(name: str, ip: str, pac_key: str, size: str = "0x1000", irq_key: str | None = None, clk: str | None = None, params: dict[str, str] | None = None) -> None:
            if pac_key not in bases:
                return
            entry: dict[str, Any] = {
                "name": name,
                "ip": ip,
                "base": hex_u64(bases[pac_key]),
                "size": size,
            }
            if clk:
                entry["clock_domain"] = clk
            if irq_key and irq_key in irqs:
                entry["irq"] = irqs[irq_key]
            if params:
                entry["params"] = params
            periphs.append(entry)

        sys_irqs = [50, 51, 52, 53] if chip_id == "esp32c3" else None
        if sys_irqs and "SYSTEM" in bases:
            periphs.append({
                "name": "SYSTEM",
                "ip": "esp32c3.system",
                "base": hex_u64(bases["SYSTEM"]),
                "size": "0x1000",
                "irqs": sys_irqs,
            })
        else:
            add("SYSTEM", "esp32c3.system", "SYSTEM", "0x1000")
        add("RTC_CNTL", "esp32c3.rtc_cntl", "RTC_CNTL", "0x800")
        add("PCR", "esp32.pcr", "PCR", "0x1000", params={"sysclk_offset": hex(pcr_off), "xtal_mhz": str(xtal_mhz)})
        add("PMU", "esp32.pmu", "PMU", "0x800")
        add("LP_TIMER", "esp32.lp_timer", "LP_TIMER", "0x400", params={"freq_hz": "136000"})
        add("LP_WDT", "esp32.lp_wdt", "LP_WDT", "0x400")
        add("I2C_ANA_MST", "esp32.i2c_ana_mst", "I2C_ANA_MST", "0x100")
        if chip_id == "esp32c3":
            efuse_words = dict(efuse_words)
            efuse_words.setdefault("word_0x044", "0x00123456")
            efuse_words.setdefault("word_0x048", "0x00000200")
        add("EFUSE", "esp32c3.efuse", "EFUSE", "0x800", params=efuse_words or None)
        add("UART0", "esp32c3.uart", "UART0", "0x400", "UART0", "apb")
        add("UART1", "esp32c3.uart", "UART1", "0x400", "UART1", "apb")
        add("GPIO", "esp32c3.gpio", "GPIO", "0x800", "GPIO")
        if "SYSTIMER" in bases:
            st_irqs = [irqs.get(f"SYSTIMER_TARGET{i}") for i in range(3)]
            periphs.append({
                "name": "SYSTIMER",
                "ip": "esp32c3.systimer",
                "base": hex_u64(bases["SYSTIMER"]),
                "size": "0x1000",
                "irqs": st_irqs,
            })
        add("TIMG0", "esp32c3.timg", "TIMG0", "0x1000", "TG0_T0_LEVEL", "apb")
        add("TIMG1", "esp32c3.timg", "TIMG1", "0x1000", "TG1_T0_LEVEL", "apb")
        add("SPI2", "esp32c3.spi", "SPI2", "0x1000", "SPI2", "apb")
        add("I2C0", "esp32c3.i2c", "I2C0", "0x1000", "I2C_EXT0", "apb")
        if chip_id == "esp32c3":
            periphs.extend([
                {
                    "name": "PHY_FE",
                    "ip": "esp32.phy_stub",
                    "base": "0x60005000",
                    "size": "0x1000",
                },
                {
                    "name": "PHY_BB",
                    "ip": "esp32.phy_stub",
                    "base": "0x6001D000",
                    "size": "0x1000",
                },
                {
                    "name": "RNG",
                    "ip": "esp32.rng",
                    "base": "0x60026000",
                    "size": "0x1000",
                    "params": {"data_offset": "0x0B0"},
                },
                {
                    "name": "WIFI_MAC",
                    "ip": "esp32.wifi_mac",
                    "base": "0x60033000",
                    "size": "0x1000",
                    "irq": 0,
                },
                {
                    "name": "APB_SARADC",
                    "ip": "esp32.saradc",
                    "base": "0x60040000",
                    "size": "0x1000",
                    "irq": 43,
                },
            ])

        periphs = prune_overlaps(periphs)
        rom_stubs = parse_esp32_rom_stubs(rom_sys_dir / "ld" / chip_id / "rom")

        manifest: dict[str, Any] = {
            "id": chip_id,
            "name": pretty,
            "arch": "riscv32",
            "cpu_profile": cpu_profile,
            "intc": intc,
            "entry_addr": entry_addr,
            "cpu_clock_domain": "cpu",
            "default_clocks": {
                "cpu": cpu_hz,
                "apb": apb_hz,
                "xtal": xtal_mhz * 1_000_000,
                "systimer": 16_000_000,
            },
            "memory_regions": esp32_memory_regions(chip_id),
            "fallback_ranges": [{"start": s, "end": e} for (s, e) in fb_ranges],
            "rom_stubs": rom_stubs,
            "peripherals": periphs,
        }
        if intc_base is not None:
            manifest["intc_base"] = hex_u64(intc_base)
        if intc_ctrl_base is not None:
            manifest["intc_ctrl_base"] = hex_u64(intc_ctrl_base)
        if chip_id in {"esp32c2", "esp32c3", "esp32c6", "esp32h2", "esp32p4"}:
            manifest["svd_file"] = f"esp32/{chip_id}.svd"

        text = json.dumps(manifest, indent=2) + "\n"
        (out_dir / f"{chip_id}.json").write_text(text, encoding="utf-8")
        count += 1
    return count


def main() -> int:
    stm32_only = "--stm32-only" in sys.argv[1:]
    reg = find_registry_dir()
    metapac_dir = find_crate_dir(reg, "stm32-metapac")

    stm32_counts = generate_stm32_families(metapac_dir)
    print(f"Generated STM32 manifests: {stm32_counts} (total {sum(stm32_counts.values())})")
    if not stm32_only:
        rom_sys_dir = find_crate_dir(reg, "esp-rom-sys")
        esp32_count = generate_esp32_riscv(reg, rom_sys_dir)
        print(f"Generated ESP32 RISC-V manifests: {esp32_count}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
