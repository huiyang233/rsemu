use std::fs;
use std::path::Path;

use crate::memory::{FirmwareImage, FirmwareSegment};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirmwareFormat {
    Bin,
    Elf,
}

pub struct FirmwareLoader;

impl FirmwareLoader {
    /// Loads a firmware image from raw bytes, auto-detecting ELF32 vs flat binary.
    pub fn load_bytes(bytes: &[u8], default_bin_address: u64) -> Result<FirmwareImage, String> {
        if bytes.len() >= 4 && &bytes[0..4] == b"\x7FELF" {
            parse_elf32(bytes)
        } else {
            Ok(FirmwareImage::from_bin(default_bin_address, bytes))
        }
    }

    pub fn load_file(
        path: impl AsRef<Path>,
        default_bin_address: u64,
    ) -> Result<FirmwareImage, String> {
        let path = path.as_ref();
        let bytes = fs::read(path)
            .map_err(|err| format!("failed to read firmware file {}: {err}", path.display()))?;
        let format = detect_format(path, &bytes);

        match format {
            FirmwareFormat::Bin => Ok(FirmwareImage::from_bin(default_bin_address, &bytes)),
            FirmwareFormat::Elf => parse_elf32(&bytes),
        }
    }
}

fn detect_format(path: &Path, bytes: &[u8]) -> FirmwareFormat {
    if bytes.len() >= 4 && &bytes[0..4] == b"\x7FELF" {
        return FirmwareFormat::Elf;
    }

    match path.extension().and_then(|ext| ext.to_str()) {
        Some("elf") => FirmwareFormat::Elf,
        _ => FirmwareFormat::Bin,
    }
}

struct ElfPhdr {
    file_offset: usize,
    vaddr: u32,
    paddr: u32,
    file_size: usize,
    mem_size: usize,
}

fn parse_elf32(bytes: &[u8]) -> Result<FirmwareImage, String> {
    if bytes.len() < 52 {
        return Err("ELF file is too small".to_string());
    }
    if &bytes[0..4] != b"\x7FELF" {
        return Err("invalid ELF magic".to_string());
    }
    if bytes[4] != 1 {
        return Err("only ELF32 is supported".to_string());
    }
    if bytes[5] != 1 {
        return Err("only little-endian ELF is supported".to_string());
    }

    let entry_point = read_u32(bytes, 24)? as u64;
    let program_header_offset = read_u32(bytes, 28)? as usize;
    let section_header_offset = read_u32(bytes, 32)? as usize;
    let program_header_entry_size = read_u16(bytes, 42)? as usize;
    let program_header_count = read_u16(bytes, 44)? as usize;
    let section_header_entry_size = read_u16(bytes, 46)? as usize;
    let section_header_count = read_u16(bytes, 48)? as usize;

    if program_header_entry_size < 32 {
        return Err("unexpected ELF program header size".to_string());
    }

    let mut phdrs = Vec::new();
    for index in 0..program_header_count {
        let base = program_header_offset
            .checked_add(
                index
                    .checked_mul(program_header_entry_size)
                    .ok_or_else(|| "ELF program header offset overflow".to_string())?,
            )
            .ok_or_else(|| "ELF program header offset overflow".to_string())?;
        if base.saturating_add(32) > bytes.len() {
            return Err("ELF program header exceeds file length".to_string());
        }

        let p_type = read_u32(bytes, base)?;
        if p_type != 1 {
            continue;
        }

        phdrs.push(ElfPhdr {
            file_offset: read_u32(bytes, base + 4)? as usize,
            vaddr: read_u32(bytes, base + 8)?,
            paddr: read_u32(bytes, base + 12)?,
            file_size: read_u32(bytes, base + 16)? as usize,
            mem_size: read_u32(bytes, base + 20)? as usize,
        });
    }

    let has_overlap = phdrs.iter().enumerate().any(|(i, a)| {
        if a.mem_size == 0 {
            return false;
        }
        let a_start = u64::from(a.paddr);
        let a_end = a_start.saturating_add(a.mem_size as u64);
        phdrs[i + 1..].iter().any(|b| {
            if b.mem_size == 0 {
                return false;
            }
            let b_start = u64::from(b.paddr);
            let b_end = b_start.saturating_add(b.mem_size as u64);
            a_start < b_end && b_start < a_end
        })
    });

    if has_overlap
        && section_header_offset != 0
        && section_header_count > 0
        && section_header_entry_size >= 40
    {
        let segments = parse_overlapping_elf32_sections(
            bytes,
            &phdrs,
            section_header_offset,
            section_header_entry_size,
            section_header_count,
        )?;
        if !segments.is_empty() {
            return Ok(FirmwareImage::from_segments(segments).with_entry_point(entry_point));
        }
    }

    let mut segments = Vec::new();
    for ph in &phdrs {
        if ph.file_size == 0 {
            continue;
        }
        let file_end = ph
            .file_offset
            .checked_add(ph.file_size)
            .ok_or_else(|| "ELF load segment overflow".to_string())?;
        if file_end > bytes.len() {
            return Err("ELF load segment exceeds file length".to_string());
        }

        let mut data = vec![0u8; ph.mem_size.max(ph.file_size)];
        data[..ph.file_size].copy_from_slice(&bytes[ph.file_offset..file_end]);
        segments.push(FirmwareSegment {
            load_address: u64::from(ph.paddr),
            bytes: data,
        });
    }

    if segments.is_empty() {
        return Err("ELF file has no PT_LOAD segment".to_string());
    }

    Ok(FirmwareImage::from_segments(segments).with_entry_point(entry_point))
}

fn map_section_lma(
    phdrs: &[ElfPhdr],
    sh_addr: u32,
    sh_offset: usize,
    sh_size: usize,
    has_file_bytes: bool,
) -> u64 {
    let sh_addr_u64 = u64::from(sh_addr);
    let sh_end_u64 = sh_addr_u64.saturating_add(sh_size as u64);
    let sh_off_end = sh_offset.saturating_add(sh_size);

    let chosen = if has_file_bytes {
        phdrs.iter().find(|ph| {
            let va_start = u64::from(ph.vaddr);
            let va_end = va_start.saturating_add(ph.mem_size as u64);
            let off_end = ph.file_offset.saturating_add(ph.file_size);
            sh_addr_u64 >= va_start
                && sh_end_u64 <= va_end
                && sh_offset >= ph.file_offset
                && sh_off_end <= off_end
        })
    } else {
        None
    }
    .or_else(|| {
        phdrs.iter().find(|ph| {
            let va_start = u64::from(ph.vaddr);
            let va_end = va_start.saturating_add(ph.mem_size as u64);
            sh_addr_u64 >= va_start && sh_end_u64 <= va_end
        })
    })
    .or_else(|| {
        phdrs.iter().find(|ph| {
            let va_start = u64::from(ph.vaddr);
            let va_end = va_start.saturating_add(ph.mem_size as u64);
            sh_addr_u64 >= va_start && sh_addr_u64 < va_end
        })
    });

    match chosen {
        Some(ph) => u64::from(ph.paddr.wrapping_add(sh_addr.wrapping_sub(ph.vaddr))),
        None => sh_addr_u64,
    }
}

fn parse_overlapping_elf32_sections(
    bytes: &[u8],
    phdrs: &[ElfPhdr],
    shoff: usize,
    shentsize: usize,
    shnum: usize,
) -> Result<Vec<FirmwareSegment>, String> {
    const SHF_ALLOC: u32 = 0x2;
    const SHT_PROGBITS: u32 = 1;
    const SHT_NOBITS: u32 = 8;
    const SHT_INIT_ARRAY: u32 = 14;
    const SHT_FINI_ARRAY: u32 = 15;
    const SHT_PREINIT_ARRAY: u32 = 16;

    let mut segments = Vec::new();
    let mut loaded_ranges: Vec<(u64, u64)> = Vec::new();
    let mut nobits_sections: Vec<(u64, usize)> = Vec::new();

    for index in 0..shnum {
        let base = shoff
            .checked_add(
                index
                    .checked_mul(shentsize)
                    .ok_or_else(|| "ELF section header offset overflow".to_string())?,
            )
            .ok_or_else(|| "ELF section header offset overflow".to_string())?;
        if base.saturating_add(40) > bytes.len() {
            return Err("ELF section header exceeds file length".to_string());
        }

        let sh_type = read_u32(bytes, base + 4)?;
        let sh_flags = read_u32(bytes, base + 8)?;
        let sh_addr = read_u32(bytes, base + 12)?;
        let sh_offset = read_u32(bytes, base + 16)? as usize;
        let sh_size = read_u32(bytes, base + 20)? as usize;

        if (sh_flags & SHF_ALLOC) == 0 || sh_size == 0 {
            continue;
        }

        match sh_type {
            SHT_PROGBITS | SHT_INIT_ARRAY | SHT_FINI_ARRAY | SHT_PREINIT_ARRAY => {
                let file_end = sh_offset
                    .checked_add(sh_size)
                    .ok_or_else(|| "ELF section overflow".to_string())?;
                if file_end > bytes.len() {
                    return Err("ELF load section exceeds file length".to_string());
                }
                let lma = map_section_lma(phdrs, sh_addr, sh_offset, sh_size, true);
                loaded_ranges.push((lma, lma.saturating_add(sh_size as u64)));
                segments.push(FirmwareSegment {
                    load_address: lma,
                    bytes: bytes[sh_offset..file_end].to_vec(),
                });
            }
            SHT_NOBITS => {
                let lma = map_section_lma(phdrs, sh_addr, sh_offset, sh_size, false);
                nobits_sections.push((lma, sh_size));
            }
            _ => {}
        }
    }

    for (lma, size) in nobits_sections {
        let end = lma.saturating_add(size as u64);
        let overlaps_loaded = loaded_ranges.iter().any(|&(a, b)| lma < b && a < end);
        if overlaps_loaded {
            continue;
        }
        segments.push(FirmwareSegment {
            load_address: lma,
            bytes: vec![0u8; size],
        });
    }

    Ok(segments)
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let end = offset + 2;
    let data = bytes
        .get(offset..end)
        .ok_or_else(|| format!("ELF read out of range at 0x{offset:x}"))?;
    Ok(u16::from_le_bytes([data[0], data[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let end = offset + 4;
    let data = bytes
        .get(offset..end)
        .ok_or_else(|| format!("ELF read out of range at 0x{offset:x}"))?;
    Ok(u32::from_le_bytes([data[0], data[1], data[2], data[3]]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::address_space::{AddressSpace, MemorySegment};

    fn push_u16(buf: &mut Vec<u8>, v: u16) {
        buf.extend_from_slice(&v.to_le_bytes());
    }

    fn push_u32(buf: &mut Vec<u8>, v: u32) {
        buf.extend_from_slice(&v.to_le_bytes());
    }

    #[test]
    fn overlapping_elf32_preserves_flash_text_and_loads_rodata() {
        let flash_text = [0x13u8, 0x00, 0x00, 0x00, 0x93, 0x00, 0x10, 0x00];
        let rodata = [0xDEu8, 0xAD, 0xBE, 0xEF];
        let bss_addr = 0x4080_0000u32;
        let text_addr = 0x4200_0020u32;
        let dummy_size = 0x20000u32;
        let rodata_addr = text_addr + dummy_size + 0x100;

        let text_off = 0x100u32;
        let rodata_off = 0x120u32;
        let phoff = 52u32;
        let phnum = 3u16;
        let shoff = 0x200u32;
        let shnum = 5u16;

        let mut elf = Vec::new();
        // ELF32 header (52 bytes)
        elf.extend_from_slice(b"\x7FELF");
        elf.push(1); // ELFCLASS32
        elf.push(1); // ELFDATA2LSB
        elf.push(1); // EV_CURRENT
        elf.extend_from_slice(&[0u8; 9]);
        push_u16(&mut elf, 2); // ET_EXEC
        push_u16(&mut elf, 243); // EM_RISCV
        push_u32(&mut elf, 1); // e_version
        push_u32(&mut elf, text_addr); // e_entry
        push_u32(&mut elf, phoff);
        push_u32(&mut elf, shoff);
        push_u32(&mut elf, 0); // e_flags
        push_u16(&mut elf, 52); // e_ehsize
        push_u16(&mut elf, 32); // e_phentsize
        push_u16(&mut elf, phnum);
        push_u16(&mut elf, 40); // e_shentsize
        push_u16(&mut elf, shnum);
        push_u16(&mut elf, 0); // e_shstrndx
        assert_eq!(elf.len(), 52);

        // PT_LOAD 0: .flash.text
        push_u32(&mut elf, 1);
        push_u32(&mut elf, text_off);
        push_u32(&mut elf, text_addr);
        push_u32(&mut elf, text_addr);
        push_u32(&mut elf, flash_text.len() as u32);
        push_u32(&mut elf, flash_text.len() as u32);
        push_u32(&mut elf, 5); // PF_R | PF_X
        push_u32(&mut elf, 4);

        // PT_LOAD 1: overlapping .flash_rodata_dummy + .flash.rodata
        push_u32(&mut elf, 1);
        push_u32(&mut elf, rodata_off);
        push_u32(&mut elf, text_addr);
        push_u32(&mut elf, text_addr);
        push_u32(&mut elf, dummy_size + 0x100 + rodata.len() as u32);
        push_u32(&mut elf, dummy_size + 0x100 + rodata.len() as u32);
        push_u32(&mut elf, 6); // PF_R | PF_W
        push_u32(&mut elf, 4);

        // PT_LOAD 2: RAM .bss (NOBITS only)
        push_u32(&mut elf, 1);
        push_u32(&mut elf, 0);
        push_u32(&mut elf, bss_addr);
        push_u32(&mut elf, bss_addr);
        push_u32(&mut elf, 0);
        push_u32(&mut elf, 0x10);
        push_u32(&mut elf, 6);
        push_u32(&mut elf, 4);

        // Payload bytes
        elf.resize(text_off as usize, 0);
        elf.extend_from_slice(&flash_text);
        elf.resize(rodata_off as usize, 0);
        elf.extend_from_slice(&rodata);
        elf.resize(shoff as usize, 0);

        let write_shdr =
            |buf: &mut Vec<u8>, sh_type: u32, flags: u32, addr: u32, off: u32, sz: u32| {
                push_u32(buf, 0); // sh_name
                push_u32(buf, sh_type);
                push_u32(buf, flags);
                push_u32(buf, addr);
                push_u32(buf, off);
                push_u32(buf, sz);
                push_u32(buf, 0); // sh_link
                push_u32(buf, 0); // sh_info
                push_u32(buf, 4); // sh_addralign
                push_u32(buf, 0); // sh_entsize
            };
        // 0: SHT_NULL
        write_shdr(&mut elf, 0, 0, 0, 0, 0);
        // 1: .flash.text (PROGBITS)
        write_shdr(
            &mut elf,
            1,
            0x6,
            text_addr,
            text_off,
            flash_text.len() as u32,
        );
        // 2: .flash_rodata_dummy (NOBITS overlapping .flash.text)
        write_shdr(&mut elf, 8, 0x2, text_addr, rodata_off, dummy_size);
        // 3: .flash.rodata (PROGBITS)
        write_shdr(
            &mut elf,
            1,
            0x2,
            rodata_addr,
            rodata_off,
            rodata.len() as u32,
        );
        // 4: .dram0.bss (non-overlapping NOBITS)
        write_shdr(&mut elf, 8, 0x3, bss_addr, 0, 0x10);

        let img = parse_elf32(&elf).unwrap();
        assert_eq!(img.entry_point(), Some(u64::from(text_addr)));

        let mut space = AddressSpace::new();
        space.add_segment(MemorySegment::new(
            "ram",
            u64::from(bss_addr),
            0x100,
            true,
            true,
        ));
        space.add_segment(MemorySegment::new(
            "flash",
            0x4200_0000,
            0x40000,
            false,
            true,
        ));
        // Pre-fill RAM with non-zero bytes so we verify .bss zero-initialization.
        space
            .load_bytes(u64::from(bss_addr), &[0xAAu8; 0x10])
            .unwrap();
        for seg in img.segments() {
            space.load_bytes(seg.load_address, &seg.bytes).unwrap();
        }

        let mut got_text = [0u8; 8];
        space
            .read_mem_bytes(u64::from(text_addr), &mut got_text)
            .unwrap();
        assert_eq!(got_text, flash_text);

        let mut got_rodata = [0u8; 4];
        space
            .read_mem_bytes(u64::from(rodata_addr), &mut got_rodata)
            .unwrap();
        assert_eq!(got_rodata, rodata);

        let mut got_bss = [0xAAu8; 0x10];
        space
            .read_mem_bytes(u64::from(bss_addr), &mut got_bss)
            .unwrap();
        assert_eq!(got_bss, [0u8; 0x10]);
    }
}
