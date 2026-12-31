//! STM32 PWR (Power Control) and FLASH interface IP blocks.
//!
//! References: RM0008 / RM0090 / RM0440 PWR & FLASH chapters.

use std::collections::HashMap;

use rsemu_core::{AccessWidth, MmioPeripheral, SimContext};

use crate::{extract_read, merge_write};

/// STM32 PWR peripheral keeping voltage-scaling ready flags asserted.
#[derive(Debug)]
pub struct Stm32Pwr {
    name: String,
    csr_offset: u64,
    regs: HashMap<u64, u32>,
}

impl Stm32Pwr {
    /// Creates a new PWR block with `csr_offset` (typically `0x04` on F1/F4).
    pub fn new(name: impl Into<String>, csr_offset: u64) -> Self {
        let mut pwr = Self {
            name: name.into(),
            csr_offset,
            regs: HashMap::new(),
        };
        pwr.reset();
        pwr
    }
}

impl MmioPeripheral for Stm32Pwr {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let mut word = self.regs.get(&reg).copied().unwrap_or(0);
        if reg == self.csr_offset {
            word |= 1 << 14; // VOSRDY
        }
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, _ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        let cur = self.regs.get(&reg).copied().unwrap_or(0);
        let next = merge_write(cur, offset, width, value);
        self.regs.insert(reg, next);
    }

    fn reset(&mut self) {
        self.regs.clear();
        self.regs.insert(self.csr_offset, 1 << 14);
    }
}

/// STM32 FLASH interface controller (wait states / ACR / status register).
#[derive(Debug)]
pub struct Stm32Flash {
    name: String,
    regs: HashMap<u64, u32>,
}

impl Stm32Flash {
    /// Creates a new FLASH controller block.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            regs: HashMap::new(),
        }
    }
}

impl MmioPeripheral for Stm32Flash {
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
        self.regs
            .insert(reg, merge_write(cur, offset, width, value));
    }

    fn reset(&mut self) {
        self.regs.clear();
    }
}
