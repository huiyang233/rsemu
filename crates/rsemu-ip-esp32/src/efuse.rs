//! ESP32 eFuse Controller read-only stub with configurable default words.
//!
//! Reference: ESP32-C3 TRM Chapter 4 (eFuse Controller) and sibling RISC-V TRMs.

use std::collections::HashMap;

use rsemu_core::{AccessWidth, MmioPeripheral, SimContext};

use crate::extract_read;

/// Minimal read-only eFuse block supplying sane defaults (chip revision, 40 MHz XTAL).
pub struct Esp32C3Efuse {
    name: String,
    words: HashMap<u64, u32>,
}

impl Esp32C3Efuse {
    /// Creates a new ESP32-C3 eFuse register block (wafer rev 0.3 default).
    pub fn new(name: impl Into<String>) -> Self {
        let mut words = HashMap::new();
        // RD_MAC_SPI_SYS_3: wafer version / package hints (ESP32-C3 rev 0.3)
        words.insert(0x050, 3 << 18);
        Self {
            name: name.into(),
            words,
        }
    }

    /// Creates an eFuse block with explicit default word values.
    pub fn with_words(name: impl Into<String>, words: HashMap<u64, u32>) -> Self {
        Self {
            name: name.into(),
            words,
        }
    }
}

impl MmioPeripheral for Esp32C3Efuse {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = self.words.get(&reg).copied().unwrap_or(0);
        extract_read(word, offset, width)
    }

    fn write(&mut self, _offset: u64, _width: AccessWidth, _value: u32, _ctx: &mut SimContext<'_>) {
        // eFuse programming is ignored in this initial model.
    }
}
