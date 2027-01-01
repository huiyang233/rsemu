//! Minimal pure-Rust ELF32 symbol parser and lightweight instruction decoder for the Debug view.

use std::fs;
use std::path::Path;

/// One resolved function/data symbol from an ELF32 `.symtab`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElfSymbol {
    pub name: String,
    pub addr: u32,
    pub size: u32,
}

/// One decoded disassembly row rendered in the debugger panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisasmLine {
    pub addr: u32,
    pub bytes_hex: String,
    pub mnemonic: String,
    pub symbol: Option<String>,
}

/// Extracts sorted ELF32 symbols from a file on disk (best effort, empty for flat `.bin`).
pub fn load_elf_symbols(path: &Path) -> Vec<ElfSymbol> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    parse_elf32_symbols(&bytes)
}

/// Parses `.symtab` / `.strtab` entries from a little-endian ELF32 buffer.
pub fn parse_elf32_symbols(bytes: &[u8]) -> Vec<ElfSymbol> {
    if bytes.len() < 52 || &bytes[0..4] != b"\x7FELF" || bytes[4] != 1 || bytes[5] != 1 {
        return Vec::new();
    }
    let shoff = read_u32(bytes, 32).unwrap_or(0) as usize;
    let shentsize = read_u16(bytes, 46).unwrap_or(0) as usize;
    let shnum = read_u16(bytes, 48).unwrap_or(0) as usize;
    if shoff == 0 || shentsize < 40 {
        return Vec::new();
    }

    let mut symbols = Vec::new();
    for i in 0..shnum {
        let base = shoff.saturating_add(i.saturating_mul(shentsize));
        if base.saturating_add(40) > bytes.len() {
            break;
        }
        let sh_type = read_u32(bytes, base + 4).unwrap_or(0);
        // SHT_SYMTAB (2)
        if sh_type != 2 {
            continue;
        }
        let sym_off = read_u32(bytes, base + 16).unwrap_or(0) as usize;
        let sym_size = read_u32(bytes, base + 20).unwrap_or(0) as usize;
        let str_idx = read_u32(bytes, base + 24).unwrap_or(0) as usize;
        let sym_entsize = read_u32(bytes, base + 36).unwrap_or(16) as usize;
        if sym_entsize < 16 || str_idx >= shnum {
            continue;
        }
        let str_sh = shoff.saturating_add(str_idx.saturating_mul(shentsize));
        if str_sh.saturating_add(40) > bytes.len() {
            continue;
        }
        let str_off = read_u32(bytes, str_sh + 16).unwrap_or(0) as usize;
        let str_size = read_u32(bytes, str_sh + 20).unwrap_or(0) as usize;
        let Some(strtab) = bytes.get(str_off..str_off.saturating_add(str_size)) else {
            continue;
        };

        let count = sym_size / sym_entsize;
        for s in 0..count {
            let entry = sym_off.saturating_add(s.saturating_mul(sym_entsize));
            if entry.saturating_add(16) > bytes.len() {
                break;
            }
            let st_name = read_u32(bytes, entry).unwrap_or(0) as usize;
            let st_value = read_u32(bytes, entry + 4).unwrap_or(0);
            let st_size = read_u32(bytes, entry + 8).unwrap_or(0);
            let st_info = bytes[entry + 12];
            let st_type = st_info & 0x0F;
            // Keep FUNC (2) and OBJECT (1) symbols with non-zero addresses.
            if st_value == 0 || (st_type != 1 && st_type != 2) {
                continue;
            }
            let name = read_cstr(strtab, st_name);
            if name.is_empty() || name.starts_with('$') {
                continue;
            }
            symbols.push(ElfSymbol {
                name,
                addr: st_value & !1,
                size: st_size,
            });
        }
    }
    symbols.sort_by_key(|s| s.addr);
    symbols.dedup_by(|a, b| a.addr == b.addr && a.name == b.name);
    symbols
}

/// Resolves the closest enclosing symbol label (`name+0xoff`) for an address.
pub fn resolve_symbol(symbols: &[ElfSymbol], addr: u32) -> Option<String> {
    let target = addr & !1;
    let idx = symbols.partition_point(|s| s.addr <= target);
    let sym = idx.checked_sub(1).and_then(|i| symbols.get(i))?;
    let off = target.saturating_sub(sym.addr);
    if sym.size > 0 && off >= sym.size && off > 0x200 {
        return None;
    }
    if off == 0 {
        Some(sym.name.clone())
    } else {
        Some(format!("{}+0x{off:x}", sym.name))
    }
}

/// Finds a symbol address by exact name (case-sensitive).
pub fn find_symbol_addr(symbols: &[ElfSymbol], name: &str) -> Option<u32> {
    symbols.iter().find(|s| s.name == name).map(|s| s.addr)
}

/// Produces compact disassembly lines around `base_addr` from live memory bytes.
pub fn disassemble_window(
    base_addr: u32,
    bytes: &[u8],
    is_riscv: bool,
    symbols: &[ElfSymbol],
    max_lines: usize,
) -> Vec<DisasmLine> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + 2 <= bytes.len() && out.len() < max_lines {
        let addr = base_addr.wrapping_add(off as u32);
        let hw = u16::from_le_bytes([bytes[off], bytes[off + 1]]);
        let (len, mnemonic) = if is_riscv {
            if (hw & 0x03) != 0x03 {
                (2, decode_rv16(hw))
            } else if off + 4 <= bytes.len() {
                let w = u32::from_le_bytes([
                    bytes[off],
                    bytes[off + 1],
                    bytes[off + 2],
                    bytes[off + 3],
                ]);
                (4, decode_rv32(w))
            } else {
                break;
            }
        } else if is_thumb32(hw) && off + 4 <= bytes.len() {
            let hw2 = u16::from_le_bytes([bytes[off + 2], bytes[off + 3]]);
            (4, decode_thumb32(hw, hw2))
        } else {
            (2, decode_thumb16(hw))
        };

        let bytes_hex = bytes[off..off + len]
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(" ");
        let sym = symbols
            .iter()
            .find(|s| s.addr == addr)
            .map(|s| s.name.clone());
        out.push(DisasmLine {
            addr,
            bytes_hex,
            mnemonic,
            symbol: sym,
        });
        off += len;
    }
    out
}

fn is_thumb32(hw: u16) -> bool {
    matches!(hw >> 11, 0b11101..=0b11111)
}

fn decode_thumb16(hw: u16) -> String {
    match hw {
        0xBF00 => "nop".to_string(),
        0xBF30 => "wfi".to_string(),
        0x4770 => "bx      lr".to_string(),
        0xB500..=0xB5FF => format!("push    {{rlist=0x{:02x}, lr}}", hw & 0xFF),
        0xBD00..=0xBDFF => format!("pop     {{rlist=0x{:02x}, pc}}", hw & 0xFF),
        0xB400..=0xB4FF => format!("push    {{rlist=0x{:02x}}}", hw & 0xFF),
        0xBC00..=0xBCFF => format!("pop     {{rlist=0x{:02x}}}", hw & 0xFF),
        _ if (hw & 0xF800) == 0x2000 => {
            format!("movs    r{}, #0x{:02x}", (hw >> 8) & 7, hw & 0xFF)
        }
        _ if (hw & 0xF800) == 0x2800 => {
            format!("cmp     r{}, #0x{:02x}", (hw >> 8) & 7, hw & 0xFF)
        }
        _ if (hw & 0xF800) == 0x3000 => {
            format!("adds    r{}, #0x{:02x}", (hw >> 8) & 7, hw & 0xFF)
        }
        _ if (hw & 0xF800) == 0x3800 => {
            format!("subs    r{}, #0x{:02x}", (hw >> 8) & 7, hw & 0xFF)
        }
        _ if (hw & 0xF800) == 0x4800 => {
            format!("ldr     r{}, [pc, #0x{:x}]", (hw >> 8) & 7, (hw & 0xFF) * 4)
        }
        _ if (hw & 0xF800) == 0x6000 => {
            format!(
                "str     r{}, [r{}, #0x{:x}]",
                hw & 7,
                (hw >> 3) & 7,
                ((hw >> 6) & 0x1F) * 4
            )
        }
        _ if (hw & 0xF800) == 0x6800 => {
            format!(
                "ldr     r{}, [r{}, #0x{:x}]",
                hw & 7,
                (hw >> 3) & 7,
                ((hw >> 6) & 0x1F) * 4
            )
        }
        _ if (hw & 0xFF00) == 0x4600 => {
            let rd = (hw & 7) | ((hw >> 4) & 8);
            let rm = (hw >> 3) & 0xF;
            format!("mov     r{rd}, r{rm}")
        }
        _ if (hw & 0xF800) == 0xE000 => {
            let imm = ((hw & 0x7FF) as i16) << 5 >> 4;
            format!("b       {:+} bytes", imm + 4)
        }
        _ if (hw & 0xF000) == 0xD000 && (hw & 0x0F00) < 0x0E00 => {
            let cond = match (hw >> 8) & 0xF {
                0 => "eq",
                1 => "ne",
                2 => "cs",
                3 => "cc",
                8 => "hi",
                9 => "ls",
                10 => "ge",
                11 => "lt",
                12 => "gt",
                13 => "le",
                _ => "?",
            };
            let imm = (hw & 0xFF) as i8 as i32 * 2 + 4;
            format!("b{cond:<6} {imm:+} bytes")
        }
        _ => format!(".half   0x{hw:04X}"),
    }
}

fn decode_thumb32(hw1: u16, hw2: u16) -> String {
    if (hw1 & 0xF800) == 0xF000 && (hw2 & 0xD000) == 0xD000 {
        format!("bl      (0x{hw1:04X} 0x{hw2:04X})")
    } else if (hw1 & 0xF800) == 0xF000 && (hw2 & 0xD000) == 0x9000 {
        format!("b.w     (0x{hw1:04X} 0x{hw2:04X})")
    } else if (hw1 & 0xFBF0) == 0xF240 {
        let rd = (hw2 >> 8) & 0xF;
        format!("movw    r{rd}, ...")
    } else if (hw1 & 0xFBF0) == 0xF2C0 {
        let rd = (hw2 >> 8) & 0xF;
        format!("movt    r{rd}, ...")
    } else {
        format!(".word   0x{hw1:04X}_{hw2:04X}")
    }
}

fn decode_rv16(hw: u16) -> String {
    match hw {
        0x0001 => "c.nop".to_string(),
        0x8082 => "c.jr    ra (ret)".to_string(),
        _ => format!("c.op    0x{hw:04X}"),
    }
}

fn decode_rv32(w: u32) -> String {
    let opcode = w & 0x7F;
    let rd = (w >> 7) & 0x1F;
    let rs1 = (w >> 15) & 0x1F;
    let rs2 = (w >> 20) & 0x1F;
    let funct3 = (w >> 12) & 0x7;
    match opcode {
        0x37 => format!("lui     x{rd}, 0x{:05x}", w >> 12),
        0x17 => format!("auipc   x{rd}, 0x{:05x}", w >> 12),
        0x6F => format!("jal     x{rd}, ..."),
        0x67 => format!("jalr    x{rd}, x{rs1}"),
        0x63 => format!("branch  f3={funct3} x{rs1}, x{rs2}"),
        0x03 => format!("load    f3={funct3} x{rd}, [x{rs1}]"),
        0x23 => format!("store   f3={funct3} x{rs2}, [x{rs1}]"),
        0x13 => {
            let imm = (w as i32) >> 20;
            match funct3 {
                0 => format!("addi    x{rd}, x{rs1}, {imm}"),
                4 => format!("xori    x{rd}, x{rs1}, {imm}"),
                6 => format!("ori     x{rd}, x{rs1}, {imm}"),
                7 => format!("andi    x{rd}, x{rs1}, {imm}"),
                _ => format!("op-imm  f3={funct3} x{rd}, x{rs1}, {imm}"),
            }
        }
        0x33 => format!("alu     f3={funct3} x{rd}, x{rs1}, x{rs2}"),
        0x73 => match w {
            0x1050_0073 => "wfi".to_string(),
            0x3020_0073 => "mret".to_string(),
            0x0010_0073 => "ebreak".to_string(),
            0x0000_0073 => "ecall".to_string(),
            _ => format!("csr/sys 0x{w:08X}"),
        },
        _ => format!(".word   0x{w:08X}"),
    }
}

fn read_u16(b: &[u8], off: usize) -> Option<u16> {
    let slice = b.get(off..off + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(b: &[u8], off: usize) -> Option<u32> {
    let slice = b.get(off..off + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_cstr(strtab: &[u8], off: usize) -> String {
    let Some(tail) = strtab.get(off..) else {
        return String::new();
    };
    let end = tail.iter().position(|&c| c == 0).unwrap_or(tail.len());
    String::from_utf8_lossy(&tail[..end]).into_owned()
}
