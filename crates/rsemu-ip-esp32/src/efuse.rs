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
    /// Creates a new ESP32-C3 eFuse register block (wafer rev 0.3 and default MAC `02:00:00:12:34:56`).
    ///
    /// ESP32-C3 stores the 48-bit factory MAC in BLOCK1 in little-endian reverse byte order:
    /// - `RD_MAC_SPI_SYS_0` (`0x044`): `[mac[5], mac[4], mac[3], mac[2]]` -> `0x0012_3456`
    /// - `RD_MAC_SPI_SYS_1` (`0x048`): `[mac[1], mac[0], 0x00, 0x00]`     -> `0x0000_0200`
    ///
    /// Reading those words yields the unicast, locally-administered MAC `02:00:00:12:34:56`.
    pub fn new(name: impl Into<String>) -> Self {
        let mut words = HashMap::new();
        // Default locally-administered unicast MAC: 02:00:00:12:34:56
        words.insert(0x044, u32::from_le_bytes([0x56, 0x34, 0x12, 0x00]));
        words.insert(0x048, u32::from(u16::from_le_bytes([0x00, 0x02])));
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
