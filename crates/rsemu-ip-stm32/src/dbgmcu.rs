//! STM32 `DBGMCU` debug MCU identifier and clock-freeze register block.
//!
//! Reference:
//! - STM32F1 RM0008 §31.16 (`DBGMCU_IDCODE` @ `0xE004_2000`)
//! - STM32F4 RM0090 §38.16 (`DBGMCU_IDCODE` @ `0xE004_2000`: F405/F407 `0x413`, F411 `0x431`)
//! - STM32G4 RM0440 §47.16 (`DBGMCU_IDCODE` @ `0xE004_2000`: G431 `0x468`)

use rsemu_core::{AccessWidth, MmioPeripheral, SimContext};

use crate::{extract_read, merge_write};

/// Lightweight STM32 `DBGMCU` peripheral serving `IDCODE` (`0x00`) and RW freeze registers.
#[derive(Debug)]
pub struct Stm32Dbgmcu {
    name: String,
    idcode: u32,
    cr: u32,
    apb1_fz: u32,
    apb2_fz: u32,
}

impl Stm32Dbgmcu {
    /// Creates a new `DBGMCU` peripheral returning `idcode` at offset `0x00`.
    pub fn new(name: impl Into<String>, idcode: u32) -> Self {
        Self {
            name: name.into(),
            idcode,
            cr: 0,
            apb1_fz: 0,
            apb2_fz: 0,
        }
    }
}

impl MmioPeripheral for Stm32Dbgmcu {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            0x00 => self.idcode,
            0x04 => self.cr,
            0x08 => self.apb1_fz,
            0x0C => self.apb2_fz,
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, _ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        match reg {
            0x04 => self.cr = merge_write(self.cr, offset, width, value),
            0x08 => self.apb1_fz = merge_write(self.apb1_fz, offset, width, value),
            0x0C => self.apb2_fz = merge_write(self.apb2_fz, offset, width, value),
            _ => {}
        }
    }

    fn reset(&mut self) {
        self.cr = 0;
        self.apb1_fz = 0;
        self.apb2_fz = 0;
    }
}
