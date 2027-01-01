//! Reusable I2C peripherals: bus multiplexer, 24Cxx EEPROM, and TMP102 temperature sensor.

use rsemu_core::{FrameUpdate, I2cSlave};

// ---------------------------------------------------------------------------
// I2cBusMux
// ---------------------------------------------------------------------------

/// Multiplexer attaching multiple [`I2cSlave`] devices onto a single I2C bus.
///
/// On [`I2cSlave::address`], the first slave returning `true` (ACK) receives all
/// subsequent `write_byte`, `read_byte`, and `stop` calls until the next `STOP`
/// or `address`.
#[derive(Default)]
pub struct I2cBusMux {
    slaves: Vec<Box<dyn I2cSlave>>,
    active: Option<usize>,
}

impl std::fmt::Debug for I2cBusMux {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("I2cBusMux")
            .field("slave_count", &self.slaves.len())
            .field("active", &self.active)
            .finish()
    }
}

impl I2cBusMux {
    /// Creates an empty I2C bus multiplexer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Attaches a slave device and returns its index.
    pub fn add_slave(&mut self, slave: Box<dyn I2cSlave>) -> usize {
        let idx = self.slaves.len();
        self.slaves.push(slave);
        idx
    }

    /// Builder-style helper to attach a slave device.
    pub fn with_slave(mut self, slave: Box<dyn I2cSlave>) -> Self {
        self.add_slave(slave);
        self
    }

    /// Returns the number of attached slaves.
    pub fn len(&self) -> usize {
        self.slaves.len()
    }

    /// Returns `true` if no slaves are attached.
    pub fn is_empty(&self) -> bool {
        self.slaves.is_empty()
    }
}

impl I2cSlave for I2cBusMux {
    fn address(&mut self, addr7: u8, read: bool) -> bool {
        self.active = None;
        for (idx, slave) in self.slaves.iter_mut().enumerate() {
            if slave.address(addr7, read) {
                self.active = Some(idx);
                return true;
            }
        }
        false
    }

    fn write_byte(&mut self, data: u8) {
        if let Some(idx) = self.active
            && let Some(slave) = self.slaves.get_mut(idx)
        {
            slave.write_byte(data);
        }
    }

    fn read_byte(&mut self) -> u8 {
        if let Some(idx) = self.active
            && let Some(slave) = self.slaves.get_mut(idx)
        {
            return slave.read_byte();
        }
        0xFF
    }

    fn stop(&mut self) {
        if let Some(idx) = self.active.take()
            && let Some(slave) = self.slaves.get_mut(idx)
        {
            slave.stop();
        }
    }

    fn reset(&mut self) {
        self.active = None;
        for slave in &mut self.slaves {
            slave.reset();
        }
    }

    fn poll_frame(&mut self) -> Option<FrameUpdate> {
        for slave in &mut self.slaves {
            if let Some(frame) = slave.poll_frame() {
                return Some(frame);
            }
        }
        None
    }
}

// ---------------------------------------------------------------------------
// I2cEeprom (AT24Cxx)
// ---------------------------------------------------------------------------

/// 24Cxx-compatible I2C EEPROM supporting 1-byte and 2-byte memory addressing,
/// page-wrapped multi-byte writes, and sequential reads.
#[derive(Debug)]
pub struct I2cEeprom {
    address: u8,
    data: Vec<u8>,
    page_size: usize,
    addr_bytes: u8,
    addr_ptr: usize,
    addr_rx_left: u8,
    addr_rx_acc: usize,
    reading: bool,
    selected: bool,
}

impl I2cEeprom {
    /// Creates an EEPROM at 7-bit address `addr7` with `size_bytes` erased to `0xFF`.
    ///
    /// Automatically selects 1-byte addressing for capacities `<= 256` bytes and
    /// 2-byte addressing for larger devices. Default page size is 8 bytes for
    /// `<= 256` bytes, 32 bytes for larger devices.
    pub fn new(addr7: u8, size_bytes: usize) -> Self {
        let size = size_bytes.max(1);
        let addr_bytes = if size <= 256 { 1 } else { 2 };
        let page_size = if size <= 256 { 8 } else { 32 };
        Self {
            address: addr7 & 0x7F,
            data: vec![0xFF; size],
            page_size,
            addr_bytes,
            addr_ptr: 0,
            addr_rx_left: 0,
            addr_rx_acc: 0,
            reading: false,
            selected: false,
        }
    }

    /// Overrides the write page size used for page-boundary wrapping.
    pub fn with_page_size(mut self, page_size: usize) -> Self {
        self.page_size = page_size.max(1);
        self
    }

    /// Returns the configured 7-bit I2C address.
    pub fn address(&self) -> u8 {
        self.address
    }

    /// Returns a read-only slice of the EEPROM memory contents.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Preloads bytes into EEPROM memory starting at `offset`.
    pub fn load_at(&mut self, offset: usize, bytes: &[u8]) {
        if offset >= self.data.len() {
            return;
        }
        let n = bytes.len().min(self.data.len() - offset);
        self.data[offset..offset + n].copy_from_slice(&bytes[..n]);
    }

    fn wrap_addr(&self, addr: usize) -> usize {
        addr % self.data.len()
    }
}

impl I2cSlave for I2cEeprom {
    fn address(&mut self, addr7: u8, read: bool) -> bool {
        if (addr7 & 0x7F) == self.address {
            self.selected = true;
            self.reading = read;
            if !read {
                self.addr_rx_left = self.addr_bytes;
                self.addr_rx_acc = 0;
            }
            true
        } else {
            self.selected = false;
            false
        }
    }

    fn write_byte(&mut self, data: u8) {
        if !self.selected || self.reading {
            return;
        }
        if self.addr_rx_left > 0 {
            self.addr_rx_acc = (self.addr_rx_acc << 8) | usize::from(data);
            self.addr_rx_left -= 1;
            if self.addr_rx_left == 0 {
                self.addr_ptr = self.wrap_addr(self.addr_rx_acc);
            }
            return;
        }
        let idx = self.addr_ptr;
        if let Some(cell) = self.data.get_mut(idx) {
            *cell = data;
        }
        // Page write wraps within the current page boundary.
        let page_base = (idx / self.page_size) * self.page_size;
        let next_in_page = (idx - page_base + 1) % self.page_size;
        self.addr_ptr = self.wrap_addr(page_base + next_in_page);
    }

    fn read_byte(&mut self) -> u8 {
        if !self.selected || !self.reading {
            return 0xFF;
        }
        let out = self.data.get(self.addr_ptr).copied().unwrap_or(0xFF);
        self.addr_ptr = self.wrap_addr(self.addr_ptr.wrapping_add(1));
        out
    }

    fn stop(&mut self) {
        self.selected = false;
        self.reading = false;
        self.addr_rx_left = 0;
    }

    fn reset(&mut self) {
        self.addr_ptr = 0;
        self.addr_rx_left = 0;
        self.addr_rx_acc = 0;
        self.reading = false;
        self.selected = false;
    }
}

// ---------------------------------------------------------------------------
// Tmp102 temperature sensor
// ---------------------------------------------------------------------------

/// TI TMP102 12-bit I2C digital temperature sensor (0.0625 °C/LSB).
///
/// Registers (addressed via pointer byte):
/// - `0x00`: Temperature (RO, 12-bit signed left-justified in 16-bit big-endian)
/// - `0x01`: Configuration (RW, power-on default `0x60A0`)
/// - `0x02`: T_LOW limit (RW, default `0x4B00` = 75.0 °C)
/// - `0x03`: T_HIGH limit (RW, default `0x5000` = 80.0 °C)
#[derive(Debug)]
pub struct Tmp102 {
    address: u8,
    pointer: u8,
    temp_raw: i16,
    config: u16,
    t_low: u16,
    t_high: u16,
    write_phase: u8,
    write_hi: u8,
    read_idx: u8,
    selected: bool,
    reading: bool,
}

impl Tmp102 {
    /// Creates a new TMP102 sensor at 7-bit address `addr7` (default ambient 25.0 °C).
    pub fn new(addr7: u8) -> Self {
        Self {
            address: addr7 & 0x7F,
            pointer: 0,
            temp_raw: 25 * 16, // 25.0 °C at 0.0625 °C/LSB
            config: 0x60A0,
            t_low: 0x4B00,
            t_high: 0x5000,
            write_phase: 0,
            write_hi: 0,
            read_idx: 0,
            selected: false,
            reading: false,
        }
    }

    /// Returns the configured 7-bit I2C address.
    pub fn address(&self) -> u8 {
        self.address
    }

    /// Sets the simulated temperature in degrees Celsius (clamped to 12-bit signed range).
    pub fn set_temperature_c(&mut self, temp_c: f32) {
        let scaled = (temp_c * 16.0).round();
        let clamped = scaled.clamp(-2048.0, 2047.0) as i16;
        self.temp_raw = clamped;
    }

    /// Returns the simulated temperature in degrees Celsius.
    pub fn temperature_c(&self) -> f32 {
        f32::from(self.temp_raw) / 16.0
    }

    /// Sets the raw 12-bit signed temperature value (clamped to `-2048..=2047`).
    pub fn set_raw_temp(&mut self, raw_12bit: i16) {
        self.temp_raw = raw_12bit.clamp(-2048, 2047);
    }

    /// Returns the raw 12-bit signed temperature value.
    pub fn raw_temp(&self) -> i16 {
        self.temp_raw
    }

    fn current_reg(&self) -> u16 {
        match self.pointer & 0x03 {
            0 => (self.temp_raw << 4) as u16,
            1 => self.config,
            2 => self.t_low,
            _ => self.t_high,
        }
    }

    fn set_current_reg(&mut self, val: u16) {
        match self.pointer & 0x03 {
            0 => {} // Temperature register is read-only.
            1 => self.config = val,
            2 => self.t_low = val,
            _ => self.t_high = val,
        }
    }
}

impl I2cSlave for Tmp102 {
    fn address(&mut self, addr7: u8, read: bool) -> bool {
        if (addr7 & 0x7F) == self.address {
            self.selected = true;
            self.reading = read;
            self.write_phase = 0;
            self.read_idx = 0;
            true
        } else {
            self.selected = false;
            false
        }
    }

    fn write_byte(&mut self, data: u8) {
        if !self.selected || self.reading {
            return;
        }
        match self.write_phase {
            0 => {
                self.pointer = data & 0x03;
                self.write_phase = 1;
            }
            1 => {
                self.write_hi = data;
                self.write_phase = 2;
            }
            _ => {
                let val = u16::from_be_bytes([self.write_hi, data]);
                self.set_current_reg(val);
                self.write_phase = 1;
            }
        }
    }

    fn read_byte(&mut self) -> u8 {
        if !self.selected || !self.reading {
            return 0xFF;
        }
        let reg = self.current_reg();
        let byte = if self.read_idx.is_multiple_of(2) {
            (reg >> 8) as u8
        } else {
            (reg & 0xFF) as u8
        };
        self.read_idx = self.read_idx.wrapping_add(1);
        byte
    }

    fn stop(&mut self) {
        self.selected = false;
        self.reading = false;
        self.write_phase = 0;
        self.read_idx = 0;
    }

    fn reset(&mut self) {
        self.pointer = 0;
        self.config = 0x60A0;
        self.t_low = 0x4B00;
        self.t_high = 0x5000;
        self.write_phase = 0;
        self.read_idx = 0;
        self.selected = false;
        self.reading = false;
    }
}
