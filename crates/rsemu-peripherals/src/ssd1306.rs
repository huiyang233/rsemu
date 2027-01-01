//! SSD1306 monochrome OLED display controller over I2C.

use rsemu_core::{FrameUpdate, I2cSlave};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AddressingMode {
    Horizontal,
    Vertical,
    Page,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StreamKind {
    Command,
    Data,
}

/// Protocol and framebuffer state for an SSD1306 OLED controller.
#[derive(Debug)]
pub struct Ssd1306Core {
    /// Display width in pixels.
    pub width: u16,
    /// Display height in pixels.
    pub height: u16,

    pub(crate) addressing_mode: AddressingMode,
    /// Start page of the active addressing window (`0..pages`).
    pub page_start: u8,
    /// Inclusive end page of the active addressing window (`0..pages`).
    pub page_end: u8,
    /// Start column of the active addressing window (`0..width`).
    pub col_start: u8,
    /// Inclusive end column of the active addressing window (`0..width`).
    pub col_end: u8,
    /// Current page cursor.
    pub page: u8,
    /// Current column cursor.
    pub col: u8,

    pub(crate) stream_kind: Option<StreamKind>,
    pub(crate) awaiting_control: bool,
    pub(crate) single_byte_mode: bool,
    /// Active multi-byte command opcode awaiting parameter bytes.
    pub pending_cmd: Option<u8>,
    /// Remaining parameter bytes expected for `pending_cmd`.
    pub pending_left: u8,
    /// Buffered parameter bytes for `pending_cmd`.
    pub pending_args: [u8; 2],
    /// Number of parameter bytes stored in `pending_args`.
    pub pending_filled: u8,

    /// Display on/off flag (`0xAF` on, `0xAE` off). Defaults to `true` so
    /// simplified tests that write GDDRAM without sending `0xAF` still render.
    pub display_on: bool,
    /// Inverse display flag (`0xA7` inverse, `0xA6` normal).
    pub inverse: bool,
    /// Entire display ON override (`0xA5` on, `0xA4` resume RAM).
    pub entire_display_on: bool,
    /// Horizontal segment remap (`0xA1` flip, `0xA0` normal).
    pub segment_remap: bool,
    /// COM output scan direction (`0xC8` flipped, `0xC0` normal).
    pub com_scan_dec: bool,
    /// Display start line (`0x40..=0x7F`, range `0..=63`).
    pub start_line: u8,
    /// Contrast register (`0x81`, `0x00..=0xFF`).
    pub contrast: u8,

    /// Raw GDDRAM bytes (page-major, 8 vertical pixels per byte, LSB on top).
    pub gddram: Vec<u8>,
    /// Dirty flag set on any GDDRAM or visual state mutation.
    pub dirty: bool,
    /// Total GDDRAM data bytes written since construction or reset.
    pub data_bytes_written: u32,
}

impl Ssd1306Core {
    /// Creates a new SSD1306 core sized `width x height`.
    pub fn new(width: u16, height: u16) -> Self {
        let pages = Self::page_count(height);
        let fb_len = usize::from(width) * usize::from(pages);
        let col_end = width.saturating_sub(1).min(u16::from(u8::MAX)) as u8;
        let page_end = pages.saturating_sub(1);
        Self {
            width,
            height,
            addressing_mode: AddressingMode::Page,
            page_start: 0,
            page_end,
            col_start: 0,
            col_end,
            page: 0,
            col: 0,
            stream_kind: None,
            awaiting_control: true,
            single_byte_mode: false,
            pending_cmd: None,
            pending_left: 0,
            pending_args: [0; 2],
            pending_filled: 0,
            display_on: true,
            inverse: false,
            entire_display_on: false,
            segment_remap: false,
            com_scan_dec: false,
            start_line: 0,
            contrast: 0x7F,
            gddram: vec![0; fb_len],
            dirty: false,
            data_bytes_written: 0,
        }
    }

    fn page_count(height: u16) -> u8 {
        height.div_ceil(8).max(1).min(u16::from(u8::MAX)) as u8
    }

    fn max_col(&self) -> u8 {
        self.width.saturating_sub(1).min(u16::from(u8::MAX)) as u8
    }

    fn max_page(&self) -> u8 {
        Self::page_count(self.height).saturating_sub(1)
    }

    /// Clears GDDRAM and restores power-on defaults.
    pub fn reset(&mut self) {
        let max_col = self.max_col();
        let max_page = self.max_page();
        self.addressing_mode = AddressingMode::Page;
        self.page_start = 0;
        self.page_end = max_page;
        self.col_start = 0;
        self.col_end = max_col;
        self.page = 0;
        self.col = 0;
        self.clear_transaction_state();
        self.display_on = true;
        self.inverse = false;
        self.entire_display_on = false;
        self.segment_remap = false;
        self.com_scan_dec = false;
        self.start_line = 0;
        self.contrast = 0x7F;
        self.gddram.fill(0);
        self.dirty = false;
        self.data_bytes_written = 0;
    }

    fn clear_transaction_state(&mut self) {
        self.stream_kind = None;
        self.awaiting_control = true;
        self.single_byte_mode = false;
        self.pending_cmd = None;
        self.pending_left = 0;
        self.pending_filled = 0;
    }

    fn pixel_is_on(&self, out_x: usize, out_y: usize) -> bool {
        if !self.display_on {
            return false;
        }
        let lit = if self.entire_display_on {
            true
        } else {
            let w = usize::from(self.width);
            let h = usize::from(self.height);
            if w == 0 || h == 0 {
                return false;
            }
            let src_x = if self.segment_remap {
                w - 1 - out_x
            } else {
                out_x
            };
            let com = if self.com_scan_dec {
                h - 1 - out_y
            } else {
                out_y
            };
            let ram_y = (com + usize::from(self.start_line)) % h;
            let page = ram_y / 8;
            let bit = ram_y % 8;
            let idx = page * w + src_x;
            self.gddram
                .get(idx)
                .is_some_and(|&byte| ((byte >> bit) & 1) != 0)
        };
        lit ^ self.inverse
    }

    /// Renders the current display state as packed little-endian RGBA `u32` pixels (`[R, G, B, A]`).
    pub fn render_u32(&self) -> Vec<u32> {
        let w = usize::from(self.width);
        let h = usize::from(self.height);
        let mut out = vec![0xFF00_0000u32; w * h];
        if !self.display_on {
            return out;
        }
        for y in 0..h {
            for x in 0..w {
                if self.pixel_is_on(x, y) {
                    out[y * w + x] = 0xFFFF_FFFF;
                }
            }
        }
        out
    }

    /// Renders the current display state as an RGBA8888 byte buffer (`4 * width * height` bytes).
    pub fn render_rgba(&self) -> Vec<u8> {
        let w = usize::from(self.width);
        let h = usize::from(self.height);
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let offset = (y * w + x) * 4;
                let v = if self.pixel_is_on(x, y) { 0xFF } else { 0x00 };
                out[offset] = v;
                out[offset + 1] = v;
                out[offset + 2] = v;
                out[offset + 3] = 0xFF;
            }
        }
        out
    }

    /// Returns a newly rendered frame if any GDDRAM or visual state changed since the last call.
    pub fn latest_frame(&mut self) -> Option<Vec<u32>> {
        if !self.dirty {
            return None;
        }
        self.dirty = false;
        Some(self.render_u32())
    }

    fn command_arg_count(cmd: u8) -> u8 {
        match cmd {
            0x20 | 0x81 | 0x8D | 0xA8 | 0xD3 | 0xD5 | 0xD9 | 0xDA | 0xDB => 1,
            0x21 | 0x22 => 2,
            _ => 0,
        }
    }

    /// Feeds one command byte into the controller state machine.
    pub fn write_command(&mut self, byte: u8) {
        if self.pending_left > 0 {
            let idx = usize::from(self.pending_filled.min(1));
            self.pending_args[idx] = byte;
            self.pending_filled = self.pending_filled.saturating_add(1);
            self.pending_left = self.pending_left.saturating_sub(1);
            if self.pending_left == 0 {
                self.apply_pending_command();
            }
            return;
        }

        let max_col = self.max_col();
        let max_page = self.max_page();

        match byte {
            0x00..=0x0F => {
                self.col = ((self.col & 0xF0) | (byte & 0x0F)).min(max_col);
                return;
            }
            0x10..=0x1F => {
                self.col = ((self.col & 0x0F) | ((byte & 0x0F) << 4)).min(max_col);
                return;
            }
            0x40..=0x7F => {
                let next = byte & 0x3F;
                if self.start_line != next {
                    self.start_line = next;
                    self.dirty = true;
                }
                return;
            }
            0xA0 => {
                if self.segment_remap {
                    self.segment_remap = false;
                    self.dirty = true;
                }
                return;
            }
            0xA1 => {
                if !self.segment_remap {
                    self.segment_remap = true;
                    self.dirty = true;
                }
                return;
            }
            0xA4 => {
                if self.entire_display_on {
                    self.entire_display_on = false;
                    self.dirty = true;
                }
                return;
            }
            0xA5 => {
                if !self.entire_display_on {
                    self.entire_display_on = true;
                    self.dirty = true;
                }
                return;
            }
            0xA6 => {
                if self.inverse {
                    self.inverse = false;
                    self.dirty = true;
                }
                return;
            }
            0xA7 => {
                if !self.inverse {
                    self.inverse = true;
                    self.dirty = true;
                }
                return;
            }
            0xAE => {
                if self.display_on {
                    self.display_on = false;
                    self.dirty = true;
                }
                return;
            }
            0xAF => {
                if !self.display_on {
                    self.display_on = true;
                    self.dirty = true;
                }
                return;
            }
            0xB0..=0xB7 => {
                self.page = (byte & 0x0F).min(max_page);
                return;
            }
            0xC0 => {
                if self.com_scan_dec {
                    self.com_scan_dec = false;
                    self.dirty = true;
                }
                return;
            }
            0xC8 => {
                if !self.com_scan_dec {
                    self.com_scan_dec = true;
                    self.dirty = true;
                }
                return;
            }
            _ => {}
        }

        let argc = Self::command_arg_count(byte);
        if argc > 0 {
            self.pending_cmd = Some(byte);
            self.pending_left = argc;
            self.pending_filled = 0;
        }
    }

    fn apply_pending_command(&mut self) {
        let Some(cmd) = self.pending_cmd.take() else {
            return;
        };
        let a0 = self.pending_args[0];
        let a1 = self.pending_args[1];
        self.pending_left = 0;
        self.pending_filled = 0;

        let max_col = self.max_col();
        let max_page = self.max_page();

        match cmd {
            0x20 => {
                self.addressing_mode = match a0 & 0x03 {
                    0x00 => AddressingMode::Horizontal,
                    0x01 => AddressingMode::Vertical,
                    _ => AddressingMode::Page,
                };
            }
            0x21 => {
                // Clamp against full display bounds rather than the prior narrowed window.
                self.col_start = a0.min(max_col);
                self.col_end = a1.min(max_col).max(self.col_start);
                self.col = self.col_start;
            }
            0x22 => {
                // Clamp against full display page count rather than the prior narrowed window.
                self.page_start = a0.min(max_page);
                self.page_end = a1.min(max_page).max(self.page_start);
                self.page = self.page_start;
            }
            0x81 => {
                self.contrast = a0;
            }
            _ => {}
        }
    }

    /// Writes one byte to GDDRAM at the current cursor and advances the cursor.
    pub fn write_data(&mut self, byte: u8) {
        let page = self.page.min(self.max_page());
        let col = self.col.min(self.max_col());
        let idx = usize::from(page) * usize::from(self.width) + usize::from(col);
        if let Some(cell) = self.gddram.get_mut(idx) {
            *cell = byte;
            self.dirty = true;
            self.data_bytes_written = self.data_bytes_written.saturating_add(1);
        }
        self.advance_cursor();
    }

    fn advance_cursor(&mut self) {
        match self.addressing_mode {
            AddressingMode::Page => {
                if self.col < self.col_end {
                    self.col = self.col.saturating_add(1);
                } else {
                    self.col = self.col_start;
                }
            }
            AddressingMode::Horizontal => {
                if self.col < self.col_end {
                    self.col = self.col.saturating_add(1);
                } else {
                    self.col = self.col_start;
                    if self.page < self.page_end {
                        self.page = self.page.saturating_add(1);
                    } else {
                        self.page = self.page_start;
                    }
                }
            }
            AddressingMode::Vertical => {
                if self.page < self.page_end {
                    self.page = self.page.saturating_add(1);
                } else {
                    self.page = self.page_start;
                    if self.col < self.col_end {
                        self.col = self.col.saturating_add(1);
                    } else {
                        self.col = self.col_start;
                    }
                }
            }
        }
    }
}

/// SSD1306 OLED display peripheral implementing [`I2cSlave`].
#[derive(Debug)]
pub struct Ssd1306I2c {
    core: Ssd1306Core,
    address: u8,
}

impl Ssd1306I2c {
    /// Creates a new SSD1306 I2C peripheral.
    pub fn new(width: u16, height: u16, _i2c_peripheral: String, address: u8) -> Self {
        Self {
            core: Ssd1306Core::new(width, height),
            address: address & 0x7F,
        }
    }

    /// Creates a new SSD1306 I2C peripheral with explicit 7-bit address.
    pub fn with_address(width: u16, height: u16, address: u8) -> Self {
        Self {
            core: Ssd1306Core::new(width, height),
            address: address & 0x7F,
        }
    }

    /// Display width in pixels.
    pub fn width(&self) -> u16 {
        self.core.width
    }

    /// Display height in pixels.
    pub fn height(&self) -> u16 {
        self.core.height
    }

    /// Configured 7-bit I2C slave address.
    pub fn address(&self) -> u8 {
        self.address
    }

    /// Returns a freshly rendered frame if dirty, clearing the dirty flag.
    pub fn latest_frame(&mut self) -> Option<Vec<u32>> {
        self.core.latest_frame()
    }

    /// Renders the current display state as an RGBA8888 byte buffer.
    pub fn render_rgba(&self) -> Vec<u8> {
        self.core.render_rgba()
    }

    /// Returns a read-only slice of the raw GDDRAM buffer.
    pub fn framebuffer(&self) -> &[u8] {
        &self.core.gddram
    }

    /// Total GDDRAM data bytes written since creation or reset.
    pub fn data_bytes_written(&self) -> u32 {
        self.core.data_bytes_written
    }

    /// Number of non-zero bytes currently stored in GDDRAM.
    pub fn nonzero_bytes(&self) -> usize {
        self.core.gddram.iter().filter(|&&b| b != 0).count()
    }

    /// Current contrast register value (`0x81`).
    pub fn contrast(&self) -> u8 {
        self.core.contrast
    }

    /// Returns `true` if the display is currently turned ON (`0xAF`).
    pub fn is_display_on(&self) -> bool {
        self.core.display_on
    }

    /// Returns `true` if display inversion (`0xA7`) is active.
    pub fn is_inverse(&self) -> bool {
        self.core.inverse
    }

    /// Clears GDDRAM and restores power-on defaults.
    pub fn reset(&mut self) {
        self.core.reset();
    }
}

impl I2cSlave for Ssd1306I2c {
    fn address(&mut self, addr7: u8, read: bool) -> bool {
        if addr7 == self.address && !read {
            self.core.clear_transaction_state();
            true
        } else {
            false
        }
    }

    fn write_byte(&mut self, data: u8) {
        if self.core.awaiting_control {
            // Bit 7 (Co) = 1 means only one command/data byte follows before the next control byte.
            // Bit 6 (D/C#) = 1 selects GDDRAM data, 0 selects command.
            let co = (data & 0x80) != 0;
            let next_kind = if (data & 0x40) != 0 {
                StreamKind::Data
            } else {
                StreamKind::Command
            };
            if next_kind == StreamKind::Data && self.core.stream_kind == Some(StreamKind::Command) {
                self.core.pending_cmd = None;
                self.core.pending_left = 0;
                self.core.pending_filled = 0;
            }
            self.core.stream_kind = Some(next_kind);
            self.core.single_byte_mode = co;
            self.core.awaiting_control = false;
            return;
        }

        match self.core.stream_kind {
            Some(StreamKind::Command) => self.core.write_command(data),
            Some(StreamKind::Data) => self.core.write_data(data),
            None => {}
        }

        if self.core.single_byte_mode {
            self.core.awaiting_control = true;
        }
    }

    fn read_byte(&mut self) -> u8 {
        0
    }

    fn stop(&mut self) {
        self.core.clear_transaction_state();
    }

    fn reset(&mut self) {
        self.core.reset();
    }

    fn poll_frame(&mut self) -> Option<FrameUpdate> {
        self.core.latest_frame().map(|pixels| FrameUpdate {
            width: self.core.width,
            height: self.core.height,
            pixels,
        })
    }
}
