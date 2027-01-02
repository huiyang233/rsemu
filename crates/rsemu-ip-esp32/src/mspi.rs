//! ESP32-C3 / C6 / H2 / S3 MSPI / SPI1 Flash Controller (`0x6000_2000`).
//!
//! References:
//! - ESP32-C3 TRM Chapter 24 (SPI Controller / MSPI1)
//! - ESP32-S3 TRM Chapter 27 (SPI Controller / MSPI1)
//! - ESP-IDF v5.4.5 `components/bootloader_support/bootloader_flash/src/bootloader_flash.c`
//!
//! Key register offsets:
//! - `0x000` `SPI_MEM_CMD_REG`: bits 31:18 command triggers (self-clearing on completion),
//!   bits 7:0 `SLV_ST`/`MST_ST` (0 = idle).
//! - `0x020` `SPI_MEM_USER2_REG`: bits 15:0 `USR_COMMAND_VALUE` (SPI flash opcode).
//! - `0x02C` `SPI_MEM_RD_STATUS_REG`: status register read result (`RDSR`).
//! - `0x058..=0x094` `SPI_MEM_W0_REG..SPI_MEM_W15_REG`: 64-byte command data buffer.

use std::collections::HashMap;

use rsemu_core::{AccessWidth, MmioPeripheral, SimContext};

use crate::{extract_read, merge_write};

const REG_CMD: u64 = 0x000;
const REG_ADDR: u64 = 0x004;
const REG_MOSI_DLEN: u64 = 0x018;
const REG_MISO_DLEN: u64 = 0x01C;
const REG_USER2: u64 = 0x020;
const REG_RD_STATUS: u64 = 0x02C;
const REG_W0: u64 = 0x058;

const CMD_USR: u32 = 1 << 18;
const CMD_FLASH_RDSR: u32 = 1 << 27;
const CMD_FLASH_RDID: u32 = 1 << 28;
const CMD_FLASH_READ: u32 = 1 << 31;
/// Bits 31:17 are self-clearing SPI1 flash command trigger bits (includes bit 17 `FLASH_PE`).
const CMD_TRIGGER_MASK: u32 = 0xFFFE_0000;

/// Default JEDEC Flash ID (GigaDevice 4MB: mfr `0xC8`, type `0x40`, cap `0x16`).
const DEFAULT_JEDEC_ID: u32 = 0x0016_40C8;

/// Standard ESP-IDF partition table flash offset.
const DEFAULT_PART_TABLE_OFFSET: usize = 0x8000;

/// Builds a default 64 KB flash image containing a valid ESP-IDF partition table
/// (`nvs`, `phy_init`, `factory`) plus its RFC 1321 MD5 record at `0x8000`.
pub fn default_flash_image() -> Vec<u8> {
    let mut flash = vec![0xFFu8; 0x9000];
    let write_entry =
        |buf: &mut [u8], idx: usize, ty: u8, sub: u8, off: u32, sz: u32, lbl: &[u8]| {
            let base = DEFAULT_PART_TABLE_OFFSET + idx * 32;
            buf[base] = 0xAA;
            buf[base + 1] = 0x50;
            buf[base + 2] = ty;
            buf[base + 3] = sub;
            buf[base + 4..base + 8].copy_from_slice(&off.to_le_bytes());
            buf[base + 8..base + 12].copy_from_slice(&sz.to_le_bytes());
            buf[base + 12..base + 28].fill(0);
            let n = lbl.len().min(16);
            buf[base + 12..base + 12 + n].copy_from_slice(&lbl[..n]);
            buf[base + 28..base + 32].fill(0);
        };
    write_entry(&mut flash, 0, 0x01, 0x02, 0x00_9000, 0x00_5000, b"nvs");
    write_entry(&mut flash, 1, 0x01, 0x01, 0x00_E000, 0x00_1000, b"phy_init");
    write_entry(&mut flash, 2, 0x00, 0x00, 0x01_0000, 0x10_0000, b"factory");
    // MD5 checksum record over the 3 entries (96 bytes).
    const MD5_DIGEST: [u8; 16] = [
        0x39, 0x12, 0x23, 0x67, 0x15, 0xC6, 0xD9, 0xF4, 0xCF, 0x12, 0x3E, 0x53, 0xD2, 0xA3, 0x8B,
        0x8C,
    ];
    let md5_off = DEFAULT_PART_TABLE_OFFSET + 3 * 32;
    flash[md5_off] = 0xEB;
    flash[md5_off + 1] = 0xEB;
    flash[md5_off + 2..md5_off + 16].fill(0xFF);
    flash[md5_off + 16..md5_off + 32].copy_from_slice(&MD5_DIGEST);
    flash
}

/// Minimal ESP32 MSPI/SPI1 Flash controller peripheral.
pub struct Esp32Mspi {
    name: String,
    jedec_id: u32,
    flash: Vec<u8>,
    sr1: u8,
    sr2: u8,
    sr3: u8,
    regs: HashMap<u64, u32>,
}

impl Esp32Mspi {
    /// Creates a new ESP32 MSPI/SPI1 controller returning a 4MB JEDEC Flash ID (`0x001640C8`)
    /// backed by a default ESP-IDF partition table at flash offset `0x8000`.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            jedec_id: DEFAULT_JEDEC_ID,
            flash: default_flash_image(),
            sr1: 0,
            sr2: 0,
            sr3: 0,
            regs: HashMap::new(),
        }
    }

    /// Overrides the 24-bit JEDEC Flash ID returned for `RDID` (`0x9F`) commands.
    pub fn with_jedec_id(mut self, jedec_id: u32) -> Self {
        self.jedec_id = jedec_id & 0x00FF_FFFF;
        self
    }

    /// Attaches a backing SPI flash image served by read commands (`0x03`/`0x0B`/`0x3B`/`0x6B`/`0xBB`/`0xEB` and `CMD_FLASH_READ`).
    pub fn with_flash_data(mut self, data: Vec<u8>) -> Self {
        self.flash = data;
        self
    }

    fn read_flash_to_wbuf(&mut self) {
        let addr = (self.regs.get(&REG_ADDR).copied().unwrap_or(0) & 0x00FF_FFFF) as usize;
        let bitlen_m1 = self.regs.get(&REG_MISO_DLEN).copied().unwrap_or(0) & 0x1FF;
        let nbytes = (((bitlen_m1 as usize) + 8) / 8).clamp(1, 64);
        let words = nbytes.div_ceil(4);
        for w in 0..words {
            let mut val = 0u32;
            for b in 0..4 {
                let idx = w * 4 + b;
                let byte = if idx < nbytes {
                    self.flash.get(addr + idx).copied().unwrap_or(0xFF)
                } else {
                    0xFF
                };
                val |= u32::from(byte) << (b * 8);
            }
            self.regs.insert(REG_W0 + (w as u64) * 4, val);
        }
    }

    fn execute_usr_command(&mut self) {
        let opcode = (self.regs.get(&REG_USER2).copied().unwrap_or(0) & 0xFF) as u8;
        match opcode {
            // JEDEC RDID: manufacturer, memory type, capacity (3 bytes in W0).
            0x9F => {
                self.regs.insert(REG_W0, self.jedec_id);
            }
            // WREN / WRDI: set or clear Write Enable Latch (SR1 bit 1).
            0x06 => {
                self.sr1 |= 0x02;
            }
            0x04 => {
                self.sr1 &= !0x02;
            }
            // RDSR1 / RDSR2 / RDSR3: return modeled status registers (WIP=0).
            0x05 => {
                let v = u32::from(self.sr1 & !0x01);
                self.regs.insert(REG_W0, v);
                self.regs.insert(REG_RD_STATUS, v);
            }
            0x35 => {
                let v = u32::from(self.sr2);
                self.regs.insert(REG_W0, v);
                self.regs.insert(REG_RD_STATUS, v);
            }
            0x15 => {
                let v = u32::from(self.sr3);
                self.regs.insert(REG_W0, v);
                self.regs.insert(REG_RD_STATUS, v);
            }
            // WRSR (1-byte SR1 or 2-byte SR1+SR2 for GigaDevice/Winbond QE enable).
            0x01 => {
                let w0 = self.regs.get(&REG_W0).copied().unwrap_or(0);
                let mosi_bits = self.regs.get(&REG_MOSI_DLEN).copied().unwrap_or(0) & 0x1FF;
                self.sr1 = (w0 as u8) & !0x03; // WIP=0, WEL cleared after write
                if mosi_bits >= 8 {
                    self.sr2 = (w0 >> 8) as u8;
                }
            }
            // WRSR2 / WRSR3: single-byte write to SR2 (QE bit) or SR3.
            0x31 => {
                let w0 = self.regs.get(&REG_W0).copied().unwrap_or(0);
                self.sr2 = w0 as u8;
                self.sr1 &= !0x02;
            }
            0x11 => {
                let w0 = self.regs.get(&REG_W0).copied().unwrap_or(0);
                self.sr3 = w0 as u8;
                self.sr1 &= !0x02;
            }
            // REMS / RES: manufacturer + device ID.
            0x90 | 0xAB => {
                let mfr = self.jedec_id & 0xFF;
                let cap = (self.jedec_id >> 16) & 0xFF;
                self.regs.insert(REG_W0, (cap << 8) | mfr);
            }
            // Standard / Fast / Dual / Quad SPI flash read commands.
            0x03 | 0x0B | 0x3B | 0x6B | 0xBB | 0xEB => {
                self.read_flash_to_wbuf();
            }
            _ => {}
        }
    }
}

impl MmioPeripheral for Esp32Mspi {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = self.regs.get(&reg).copied().unwrap_or(0);
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, _ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        let cur = self.regs.get(&reg).copied().unwrap_or(0);
        let mut next = merge_write(cur, offset, width, value);

        if reg == REG_CMD {
            if (next & CMD_USR) != 0 {
                self.execute_usr_command();
            }
            if (next & CMD_FLASH_READ) != 0 {
                self.read_flash_to_wbuf();
            }
            if (next & CMD_FLASH_RDID) != 0 {
                self.regs.insert(REG_W0, self.jedec_id);
            }
            if (next & CMD_FLASH_RDSR) != 0 {
                let v = u32::from(self.sr1 & !0x01);
                self.regs.insert(REG_W0, v);
                self.regs.insert(REG_RD_STATUS, v);
            }
            // All command triggers complete immediately; FSM remains idle (bits 7:0 = 0).
            next &= !(CMD_TRIGGER_MASK | 0xFF);
        }

        self.regs.insert(reg, next);
    }

    fn reset(&mut self) {
        self.sr1 = 0;
        self.sr2 = 0;
        self.sr3 = 0;
        self.regs.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsemu_core::{ClockTree, EventScheduler, NullInterruptController, PeriphId};

    #[test]
    fn mspi_usr_rdid_and_rdsr_clear_cmd_bit() {
        let mut mspi = Esp32Mspi::new("SPI1");
        let mut clocks = ClockTree::new();
        let mut sched = EventScheduler::new();
        let mut intc = NullInterruptController;
        let mut stop = false;
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );

        mspi.write(REG_USER2, AccessWidth::Word, 0x9F, &mut ctx);
        mspi.write(REG_CMD, AccessWidth::Word, CMD_USR, &mut ctx);
        assert_eq!(mspi.read(REG_CMD, AccessWidth::Word, &mut ctx), 0);
        assert_eq!(
            mspi.read(REG_W0, AccessWidth::Word, &mut ctx),
            DEFAULT_JEDEC_ID
        );

        mspi.write(REG_USER2, AccessWidth::Word, 0x05, &mut ctx);
        mspi.write(REG_CMD, AccessWidth::Word, CMD_USR, &mut ctx);
        assert_eq!(mspi.read(REG_CMD, AccessWidth::Word, &mut ctx), 0);
        assert_eq!(mspi.read(REG_W0, AccessWidth::Word, &mut ctx), 0);

        // WREN (0x06) + 16-bit WRSR (0x01) setting SR2.QE=1 (0x0200), then RDSR2 (0x35) readback.
        mspi.write(REG_USER2, AccessWidth::Word, 0x06, &mut ctx);
        mspi.write(REG_CMD, AccessWidth::Word, CMD_USR, &mut ctx);
        mspi.write(REG_MOSI_DLEN, AccessWidth::Word, 15, &mut ctx);
        mspi.write(REG_W0, AccessWidth::Word, 0x0200, &mut ctx);
        mspi.write(REG_USER2, AccessWidth::Word, 0x01, &mut ctx);
        mspi.write(REG_CMD, AccessWidth::Word, CMD_USR, &mut ctx);
        mspi.write(REG_USER2, AccessWidth::Word, 0x35, &mut ctx);
        mspi.write(REG_CMD, AccessWidth::Word, CMD_USR, &mut ctx);
        assert_eq!(mspi.read(REG_W0, AccessWidth::Word, &mut ctx), 0x02);
    }

    #[test]
    fn mspi_flash_pe_clears_and_reads_default_partition_table() {
        let mut mspi = Esp32Mspi::new("SPI1");
        let mut clocks = ClockTree::new();
        let mut sched = EventScheduler::new();
        let mut intc = NullInterruptController;
        let mut stop = false;
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );

        // Bit 17 (FLASH_PE) must self-clear.
        mspi.write(REG_CMD, AccessWidth::Word, 1 << 17, &mut ctx);
        assert_eq!(mspi.read(REG_CMD, AccessWidth::Word, &mut ctx), 0);

        // Read first 32 bytes of partition table at 0x8000 via CMD_FLASH_READ.
        mspi.write(REG_ADDR, AccessWidth::Word, 0x8000, &mut ctx);
        mspi.write(REG_MISO_DLEN, AccessWidth::Word, 255, &mut ctx);
        mspi.write(REG_CMD, AccessWidth::Word, CMD_FLASH_READ, &mut ctx);
        assert_eq!(mspi.read(REG_CMD, AccessWidth::Word, &mut ctx), 0);
        assert_eq!(mspi.read(REG_W0, AccessWidth::Word, &mut ctx), 0x0201_50AA);

        // Read MD5 record at 0x8060 via USR opcode 0x0B.
        mspi.write(REG_ADDR, AccessWidth::Word, 0x8060, &mut ctx);
        mspi.write(REG_MISO_DLEN, AccessWidth::Word, 255, &mut ctx);
        mspi.write(REG_USER2, AccessWidth::Word, 0x0B, &mut ctx);
        mspi.write(REG_CMD, AccessWidth::Word, CMD_USR, &mut ctx);
        assert_eq!(
            mspi.read(REG_W0, AccessWidth::Word, &mut ctx) & 0xFFFF,
            0xEBEB
        );
        assert_eq!(
            mspi.read(REG_W0 + 16, AccessWidth::Word, &mut ctx),
            0x6723_1239
        );
    }
}
