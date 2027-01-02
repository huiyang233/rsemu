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
const REG_USER2: u64 = 0x020;
const REG_RD_STATUS: u64 = 0x02C;
const REG_W0: u64 = 0x058;

const CMD_USR: u32 = 1 << 18;
const CMD_FLASH_RDSR: u32 = 1 << 27;
const CMD_FLASH_RDID: u32 = 1 << 28;
/// Bits 31:18 are self-clearing SPI1 flash command trigger bits.
const CMD_TRIGGER_MASK: u32 = 0xFFFC_0000;

/// Default JEDEC Flash ID (GigaDevice 4MB: mfr `0xC8`, type `0x40`, cap `0x16`).
const DEFAULT_JEDEC_ID: u32 = 0x0016_40C8;

/// Minimal ESP32 MSPI/SPI1 Flash controller peripheral.
pub struct Esp32Mspi {
    name: String,
    jedec_id: u32,
    regs: HashMap<u64, u32>,
}

impl Esp32Mspi {
    /// Creates a new ESP32 MSPI/SPI1 controller returning a 4MB JEDEC Flash ID (`0x001640C8`).
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            jedec_id: DEFAULT_JEDEC_ID,
            regs: HashMap::new(),
        }
    }

    /// Overrides the 24-bit JEDEC Flash ID returned for `RDID` (`0x9F`) commands.
    pub fn with_jedec_id(mut self, jedec_id: u32) -> Self {
        self.jedec_id = jedec_id & 0x00FF_FFFF;
        self
    }

    fn execute_usr_command(&mut self) {
        let opcode = (self.regs.get(&REG_USER2).copied().unwrap_or(0) & 0xFF) as u8;
        match opcode {
            // JEDEC RDID: manufacturer, memory type, capacity (3 bytes in W0).
            0x9F => {
                self.regs.insert(REG_W0, self.jedec_id);
            }
            // RDSR / RDSR2 / RDSR3: ready (WIP=0).
            0x05 | 0x35 | 0x15 => {
                self.regs.insert(REG_W0, 0);
                self.regs.insert(REG_RD_STATUS, 0);
            }
            // REMS / RES: manufacturer + device ID.
            0x90 | 0xAB => {
                let mfr = self.jedec_id & 0xFF;
                let cap = (self.jedec_id >> 16) & 0xFF;
                self.regs.insert(REG_W0, (cap << 8) | mfr);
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
            if (next & CMD_FLASH_RDID) != 0 {
                self.regs.insert(REG_W0, self.jedec_id);
            }
            if (next & CMD_FLASH_RDSR) != 0 {
                self.regs.insert(REG_W0, 0);
                self.regs.insert(REG_RD_STATUS, 0);
            }
            // All command triggers complete immediately; FSM remains idle (bits 7:0 = 0).
            next &= !(CMD_TRIGGER_MASK | 0xFF);
        }

        self.regs.insert(reg, next);
    }

    fn reset(&mut self) {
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
    }
}
