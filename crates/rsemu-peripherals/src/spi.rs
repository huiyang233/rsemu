//! Reusable SPI peripherals: loopback slave, W25Qxx NOR flash, and SPI bus mux.

use crate::PinMapping;
use rsemu_core::{FrameUpdate, GpioListener, SpiSlave};
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------
// LoopbackSpi
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct LoopbackSpiState {
    tx: Vec<u8>,
    xor_mask: u8,
}

/// Thread-safe handle for inspecting and configuring a [`LoopbackSpi`].
#[derive(Debug, Clone)]
pub struct LoopbackSpiHandle {
    state: Arc<Mutex<LoopbackSpiState>>,
}

impl LoopbackSpiHandle {
    /// Returns a copy of all captured MOSI bytes.
    pub fn tx_bytes(&self) -> Vec<u8> {
        self.state.lock().map(|s| s.tx.clone()).unwrap_or_default()
    }

    /// Drains and returns all captured MOSI bytes.
    pub fn take_tx(&self) -> Vec<u8> {
        self.state
            .lock()
            .map(|mut s| std::mem::take(&mut s.tx))
            .unwrap_or_default()
    }

    /// Clears all captured MOSI bytes.
    pub fn clear(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.tx.clear();
        }
    }

    /// Updates the XOR mask applied to echoed MISO bytes.
    pub fn set_xor_mask(&self, mask: u8) {
        if let Ok(mut s) = self.state.lock() {
            s.xor_mask = mask;
        }
    }

    /// Returns the currently configured XOR mask.
    pub fn xor_mask(&self) -> u8 {
        self.state.lock().map(|s| s.xor_mask).unwrap_or(0)
    }
}

/// Simple SPI loopback slave that echoes `mosi ^ xor_mask` on MISO and records TX bytes.
#[derive(Debug)]
pub struct LoopbackSpi {
    handle: LoopbackSpiHandle,
    cs_active: bool,
}

impl LoopbackSpi {
    /// Creates a new loopback slave with the given XOR mask.
    ///
    /// Starts selected (`cs_active = true`) so buses that do not toggle CS still work.
    pub fn new(xor_mask: u8) -> Self {
        Self {
            handle: LoopbackSpiHandle {
                state: Arc::new(Mutex::new(LoopbackSpiState {
                    tx: Vec::new(),
                    xor_mask,
                })),
            },
            cs_active: true,
        }
    }

    /// Returns a cloneable handle sharing this device's log and XOR mask.
    pub fn handle(&self) -> LoopbackSpiHandle {
        self.handle.clone()
    }

    /// Returns a copy of all captured MOSI bytes.
    pub fn tx_bytes(&self) -> Vec<u8> {
        self.handle.tx_bytes()
    }

    /// Clears all captured MOSI bytes.
    pub fn clear(&self) {
        self.handle.clear();
    }
}

impl SpiSlave for LoopbackSpi {
    fn transfer(&mut self, mosi: u8) -> u8 {
        if !self.cs_active {
            return 0xFF;
        }
        if let Ok(mut s) = self.handle.state.lock() {
            s.tx.push(mosi);
            return mosi ^ s.xor_mask;
        }
        mosi
    }

    fn chip_select(&mut self, active: bool) {
        self.cs_active = active;
    }

    fn reset(&mut self) {
        self.cs_active = true;
    }
}

// ---------------------------------------------------------------------------
// SpiFlash (W25Qxx NOR Flash)
// ---------------------------------------------------------------------------

const SR1_WEL: u8 = 0x02;
const FLASH_PAGE_SIZE: usize = 256;
const FLASH_SECTOR_SIZE: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlashState {
    Idle,
    JedecId { idx: u8 },
    ReadStatus1,
    CollectAddr { cmd: u8, addr: u32, left: u8 },
    FastReadDummy { addr: usize },
    ReadData { addr: usize },
    PageProgram { addr: usize },
}

/// W25Qxx-compatible SPI NOR flash memory model.
///
/// Supported commands:
/// - `0x9F`: Read JEDEC ID (3 bytes)
/// - `0x03`: Read Data (24-bit address, sequential)
/// - `0x0B`: Fast Read (24-bit address + 1 dummy byte, sequential)
/// - `0x06`: Write Enable (sets SR1.WEL)
/// - `0x04`: Write Disable (clears SR1.WEL)
/// - `0x05`: Read Status Register 1
/// - `0x02`: Page Program (NOR AND semantics, 256-byte page wrap)
/// - `0x20`: Sector Erase (4 KiB sector set to `0xFF`)
/// - `0xC7` / `0x60`: Chip Erase (entire array set to `0xFF`)
#[derive(Debug)]
pub struct SpiFlash {
    data: Vec<u8>,
    jedec_id: [u8; 3],
    sr1: u8,
    state: FlashState,
    cs_pin: Option<PinMapping>,
    cs_port: Option<char>,
    cs_active: bool,
}

impl SpiFlash {
    /// Creates a new erased (`0xFF`) SPI NOR flash with the given capacity in bytes.
    pub fn new(size_bytes: usize) -> Self {
        let cap_code = capacity_code(size_bytes);
        Self {
            data: vec![0xFF; size_bytes.max(FLASH_SECTOR_SIZE)],
            jedec_id: [0xEF, 0x40, cap_code],
            sr1: 0,
            state: FlashState::Idle,
            cs_pin: None,
            cs_port: None,
            cs_active: true,
        }
    }

    /// Overrides the 3-byte JEDEC ID returned by command `0x9F`.
    pub fn with_jedec_id(mut self, id: [u8; 3]) -> Self {
        self.jedec_id = id;
        self
    }

    /// Binds an optional active-low GPIO chip-select pin.
    ///
    /// When `Some`, the flash starts deselected until CS goes LOW (or
    /// `chip_select(true)` is called).
    pub fn with_cs(mut self, cs: Option<PinMapping>) -> Self {
        self.cs_active = cs.is_none();
        self.cs_port = cs.as_ref().and_then(PinMapping::normalized_port);
        self.cs_pin = cs;
        self
    }

    /// Returns a read-only view of the flash contents.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Preloads bytes into the flash starting at `offset` (ignoring out-of-range tail).
    pub fn load_at(&mut self, offset: usize, bytes: &[u8]) {
        if offset >= self.data.len() {
            return;
        }
        let n = bytes.len().min(self.data.len() - offset);
        self.data[offset..offset + n].copy_from_slice(&bytes[..n]);
    }

    /// Returns the current Status Register 1 value.
    pub fn status_reg1(&self) -> u8 {
        self.sr1
    }

    /// Returns the configured 3-byte JEDEC ID.
    pub fn jedec_id(&self) -> [u8; 3] {
        self.jedec_id
    }

    fn end_transaction(&mut self) {
        if matches!(self.state, FlashState::PageProgram { .. }) {
            self.sr1 &= !SR1_WEL;
        }
        self.state = FlashState::Idle;
    }

    fn wrap_addr(&self, addr: usize) -> usize {
        if self.data.is_empty() {
            0
        } else {
            addr % self.data.len()
        }
    }

    fn handle_cs_pin(&mut self, port: char, pin: u8, high: bool) {
        if let Some(cs) = &self.cs_pin
            && self.cs_port == Some(port.to_ascii_uppercase())
            && pin == cs.pin
        {
            self.chip_select(!high);
        }
    }
}

impl SpiSlave for SpiFlash {
    fn transfer(&mut self, mosi: u8) -> u8 {
        if !self.cs_active {
            return 0xFF;
        }

        match self.state {
            FlashState::Idle => {
                self.state = match mosi {
                    0x9F => FlashState::JedecId { idx: 0 },
                    0x05 => FlashState::ReadStatus1,
                    0x06 => {
                        self.sr1 |= SR1_WEL;
                        FlashState::Idle
                    }
                    0x04 => {
                        self.sr1 &= !SR1_WEL;
                        FlashState::Idle
                    }
                    0x03 | 0x0B | 0x02 | 0x20 => FlashState::CollectAddr {
                        cmd: mosi,
                        addr: 0,
                        left: 3,
                    },
                    0xC7 | 0x60 => {
                        if (self.sr1 & SR1_WEL) != 0 {
                            self.data.fill(0xFF);
                            self.sr1 &= !SR1_WEL;
                        }
                        FlashState::Idle
                    }
                    _ => FlashState::Idle,
                };
                0xFF
            }
            FlashState::JedecId { idx } => {
                let out = self.jedec_id.get(usize::from(idx)).copied().unwrap_or(0xFF);
                if idx < 2 {
                    self.state = FlashState::JedecId { idx: idx + 1 };
                } else {
                    self.state = FlashState::JedecId { idx: 0 };
                }
                out
            }
            FlashState::ReadStatus1 => self.sr1,
            FlashState::CollectAddr { cmd, addr, left } => {
                let next_addr = (addr << 8) | u32::from(mosi);
                let next_left = left.saturating_sub(1);
                if next_left > 0 {
                    self.state = FlashState::CollectAddr {
                        cmd,
                        addr: next_addr,
                        left: next_left,
                    };
                    return 0xFF;
                }
                let a = self.wrap_addr(next_addr as usize);
                match cmd {
                    0x03 => {
                        self.state = FlashState::ReadData { addr: a };
                    }
                    0x0B => {
                        self.state = FlashState::FastReadDummy { addr: a };
                    }
                    0x02 => {
                        self.state = FlashState::PageProgram { addr: a };
                    }
                    0x20 => {
                        if (self.sr1 & SR1_WEL) != 0 {
                            let start = (a / FLASH_SECTOR_SIZE) * FLASH_SECTOR_SIZE;
                            let end = (start + FLASH_SECTOR_SIZE).min(self.data.len());
                            if start < end {
                                self.data[start..end].fill(0xFF);
                            }
                            self.sr1 &= !SR1_WEL;
                        }
                        self.state = FlashState::Idle;
                    }
                    _ => {
                        self.state = FlashState::Idle;
                    }
                }
                0xFF
            }
            FlashState::FastReadDummy { addr } => {
                self.state = FlashState::ReadData { addr };
                0xFF
            }
            FlashState::ReadData { addr } => {
                let out = self.data.get(addr).copied().unwrap_or(0xFF);
                let next = self.wrap_addr(addr.wrapping_add(1));
                self.state = FlashState::ReadData { addr: next };
                out
            }
            FlashState::PageProgram { addr } => {
                if (self.sr1 & SR1_WEL) != 0
                    && let Some(cell) = self.data.get_mut(addr)
                {
                    // NOR flash can only clear bits (1 -> 0); erasing restores 1s.
                    *cell &= mosi;
                }
                let page_base = (addr / FLASH_PAGE_SIZE) * FLASH_PAGE_SIZE;
                let next_offset = (addr - page_base + 1) % FLASH_PAGE_SIZE;
                let next = self.wrap_addr(page_base + next_offset);
                self.state = FlashState::PageProgram { addr: next };
                0xFF
            }
        }
    }

    fn chip_select(&mut self, active: bool) {
        if self.cs_active && !active {
            self.end_transaction();
        }
        self.cs_active = active;
    }

    fn reset(&mut self) {
        self.sr1 = 0;
        self.state = FlashState::Idle;
        self.cs_active = self.cs_pin.is_none();
    }

    fn gpio_pin_changed(&mut self, port: char, pin: u8, high: bool) {
        self.handle_cs_pin(port, pin, high);
    }
}

impl GpioListener for SpiFlash {
    fn pin_changed(&mut self, port: char, pin: u8, high: bool) {
        self.handle_cs_pin(port, pin, high);
    }
}

fn capacity_code(size_bytes: usize) -> u8 {
    let mut pow = 0u8;
    let mut n = size_bytes.max(1);
    while n > 1 {
        n >>= 1;
        pow = pow.saturating_add(1);
    }
    pow
}

// ---------------------------------------------------------------------------
// SpiBusMux
// ---------------------------------------------------------------------------

struct MuxEntry {
    slave: Box<dyn SpiSlave>,
    cs_port: Option<char>,
    cs_pin: Option<u8>,
    selected: bool,
}

/// Multiplexer attaching multiple [`SpiSlave`] devices onto a single SPI bus.
///
/// Devices can be selected either explicitly via [`SpiBusMux::select`] or
/// automatically via per-slave active-low CS pins observed through
/// [`GpioListener::pin_changed`] / [`SpiSlave::gpio_pin_changed`].
#[derive(Default)]
pub struct SpiBusMux {
    entries: Vec<MuxEntry>,
    explicit_selection: Option<usize>,
}

impl std::fmt::Debug for SpiBusMux {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpiBusMux")
            .field("slave_count", &self.entries.len())
            .field("explicit_selection", &self.explicit_selection)
            .finish()
    }
}

impl SpiBusMux {
    /// Creates an empty SPI bus multiplexer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a slave without a dedicated CS pin and returns its index.
    pub fn add_slave(&mut self, slave: Box<dyn SpiSlave>) -> usize {
        let idx = self.entries.len();
        self.entries.push(MuxEntry {
            slave,
            cs_port: None,
            cs_pin: None,
            selected: false,
        });
        idx
    }

    /// Appends a slave bound to an active-low GPIO chip-select pin and returns its index.
    pub fn add_slave_with_cs(&mut self, slave: Box<dyn SpiSlave>, cs: PinMapping) -> usize {
        let idx = self.entries.len();
        self.entries.push(MuxEntry {
            slave,
            cs_port: cs.normalized_port(),
            cs_pin: Some(cs.pin),
            selected: false,
        });
        idx
    }

    /// Builder-style helper to attach a slave without a CS pin.
    pub fn with_slave(mut self, slave: Box<dyn SpiSlave>) -> Self {
        self.add_slave(slave);
        self
    }

    /// Builder-style helper to attach a slave with an active-low CS pin.
    pub fn with_slave_cs(mut self, slave: Box<dyn SpiSlave>, cs: PinMapping) -> Self {
        self.add_slave_with_cs(slave, cs);
        self
    }

    /// Explicitly selects a slave by index (or clears explicit selection with `None`).
    pub fn select(&mut self, index: Option<usize>) {
        if let Some(prev) = self.explicit_selection
            && prev < self.entries.len()
            && Some(prev) != index
        {
            self.entries[prev].selected = false;
            self.entries[prev].slave.chip_select(false);
        }
        self.explicit_selection = index.filter(|&i| i < self.entries.len());
        if let Some(idx) = self.explicit_selection {
            self.entries[idx].selected = true;
            self.entries[idx].slave.chip_select(true);
        }
    }

    /// Returns the number of attached SPI slaves.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no slaves are attached.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn active_index(&self) -> Option<usize> {
        if let Some(idx) = self.explicit_selection
            && idx < self.entries.len()
        {
            return Some(idx);
        }
        self.entries.iter().position(|e| e.selected)
    }
}

impl SpiSlave for SpiBusMux {
    fn transfer(&mut self, mosi: u8) -> u8 {
        if let Some(idx) = self.active_index() {
            return self.entries[idx].slave.transfer(mosi);
        }
        0xFF
    }

    fn chip_select(&mut self, active: bool) {
        if let Some(idx) = self.active_index() {
            self.entries[idx].selected = active;
            self.entries[idx].slave.chip_select(active);
        }
    }

    fn reset(&mut self) {
        self.explicit_selection = None;
        for entry in &mut self.entries {
            entry.selected = false;
            entry.slave.reset();
        }
    }

    fn poll_frame(&mut self) -> Option<FrameUpdate> {
        for entry in &mut self.entries {
            if let Some(frame) = entry.slave.poll_frame() {
                return Some(frame);
            }
        }
        None
    }

    fn gpio_pin_changed(&mut self, port: char, pin: u8, high: bool) {
        let pu = port.to_ascii_uppercase();
        for entry in &mut self.entries {
            if entry.cs_port == Some(pu) && entry.cs_pin == Some(pin) {
                let active = !high;
                entry.selected = active;
                entry.slave.chip_select(active);
            }
            entry.slave.gpio_pin_changed(port, pin, high);
        }
    }
}

impl GpioListener for SpiBusMux {
    fn pin_changed(&mut self, port: char, pin: u8, high: bool) {
        self.gpio_pin_changed(port, pin, high);
    }
}
