//! ST7789 TFT LCD display controller over SPI, GPIO, or parallel FSMC bus.

use crate::PinMapping;
use rsemu_core::{AccessWidth, FrameUpdate, GpioListener, ParallelDevice, SpiSlave};
use tracing::trace;

/// Color pixel encoding selected via `COLMOD` (`0x3A`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    /// 16-bit RGB565 (2 bytes per pixel).
    Rgb565,
    /// 18-bit RGB666 (3 bytes per pixel, top 6 bits per channel).
    Rgb666,
}

/// Protocol and framebuffer state for an ST7789 display controller.
#[derive(Debug)]
pub struct St7789Core {
    /// Display width in pixels.
    pub width: u16,
    /// Display height in pixels.
    pub height: u16,
    /// Packed RGB565 framebuffer (row-major, `width * height`).
    pub framebuffer: Vec<u16>,
    /// Internal full-color pixel buffer (little-endian `[R, G, B, A]`).
    pub preview_rgba: Vec<u32>,
    /// Whether the internal RGBA buffer is maintained.
    pub preview_enabled: bool,
    /// Incremented whenever a RAM write wraps past the end of the active window.
    pub frame_id: u32,
    /// Most recently received command opcode.
    pub current_cmd: Option<u8>,
    /// Parameter scratch buffer for multi-byte commands.
    pub params_buf: [u8; 4],
    /// Number of parameter bytes collected for `current_cmd`.
    pub params_len: u8,
    /// Active column window start (`CASET`).
    pub window_x0: u16,
    /// Active column window inclusive end (`CASET`).
    pub window_x1: u16,
    /// Active row window start (`RASET`).
    pub window_y0: u16,
    /// Active row window inclusive end (`RASET`).
    pub window_y1: u16,
    /// Current logical write cursor X.
    pub cursor_x: u16,
    /// Current logical write cursor Y.
    pub cursor_y: u16,
    pixel_buf: [u8; 3],
    pixel_buf_len: u8,
    /// Pixels written during the current `RAMWR` sequence.
    pub ramwr_pixels_written: u32,
    /// Display on/off flag (`0x29` on, `0x28` off). Defaults to `true` so
    /// simplified firmware/tests that skip `0x29` still render written pixels.
    pub display_on: bool,
    /// Sleep mode flag (`0x10` sleep in, `0x11` sleep out).
    pub sleep: bool,
    /// Color inversion flag (`0x21` on, `0x20` off).
    pub invert: bool,
    /// Memory data access control register (`0x36`: MY=b7, MX=b6, MV=b5, BGR=b3).
    pub madctl: u8,
    /// Optional XOR mask applied to `0x36` MADCTL writes (e.g. `0x48` for ILI9341 panels
    /// whose native portrait RGB mode writes `MX=1, BGR=1`).
    pub madctl_xor: u8,
    /// Active color encoding (`0x3A`).
    pub colmod: ColorMode,
    /// Dirty flag set on any framebuffer or visual state change.
    pub dirty: bool,
    /// Current Data/Command line state (`true` = data, `false` = command).
    pub dc: bool,
    /// Current chip-select active state (`true` = selected).
    pub cs_active: bool,
}

impl St7789Core {
    /// Creates a new ST7789 core.
    ///
    /// `output_dir` and `dump_frames` are accepted for backward compatibility
    /// and ignored so this crate remains zero-`unsafe`, `std::fs`-free, and
    /// WASM-compatible.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        width: u16,
        height: u16,
        _output_dir: String,
        _dump_frames: bool,
        preview_enabled: bool,
    ) -> Self {
        let len = usize::from(width) * usize::from(height);
        Self {
            width,
            height,
            framebuffer: vec![0; len],
            preview_rgba: if preview_enabled {
                vec![0xFF00_0000; len]
            } else {
                Vec::new()
            },
            preview_enabled,
            frame_id: 0,
            current_cmd: None,
            params_buf: [0; 4],
            params_len: 0,
            window_x0: 0,
            window_x1: width.saturating_sub(1),
            window_y0: 0,
            window_y1: height.saturating_sub(1),
            cursor_x: 0,
            cursor_y: 0,
            pixel_buf: [0; 3],
            pixel_buf_len: 0,
            ramwr_pixels_written: 0,
            display_on: true,
            sleep: false,
            invert: false,
            madctl: 0,
            madctl_xor: 0,
            colmod: ColorMode::Rgb565,
            dirty: false,
            dc: false,
            cs_active: false,
        }
    }

    /// Resets protocol state while preserving GRAM contents and display settings.
    pub fn reset_protocol(&mut self) {
        self.current_cmd = None;
        self.params_len = 0;
        self.pixel_buf_len = 0;
    }

    /// Resets protocol state and restores ST7789 register defaults (`SWRESET` / `RESX`).
    pub fn hardware_reset(&mut self) {
        self.current_cmd = None;
        self.params_len = 0;
        self.pixel_buf_len = 0;
        self.window_x0 = 0;
        self.window_x1 = self.width.saturating_sub(1);
        self.window_y0 = 0;
        self.window_y1 = self.height.saturating_sub(1);
        self.cursor_x = 0;
        self.cursor_y = 0;
        self.display_on = true;
        self.sleep = false;
        self.invert = false;
        self.madctl = 0;
        self.colmod = ColorMode::Rgb565;
        self.dirty = true;
    }

    /// Handles a single command byte.
    pub fn write_command(&mut self, cmd: u8) {
        self.current_cmd = Some(cmd);
        self.params_len = 0;
        self.pixel_buf_len = 0;
        match cmd {
            0x01 => {
                // SWRESET
                self.hardware_reset();
            }
            0x10 => {
                // SLPIN
                if !self.sleep {
                    self.sleep = true;
                    self.dirty = true;
                }
            }
            0x11 => {
                // SLPOUT
                if self.sleep {
                    self.sleep = false;
                    self.dirty = true;
                }
            }
            0x20 => {
                // INVOFF
                if self.invert {
                    self.invert = false;
                    self.dirty = true;
                }
            }
            0x21 => {
                // INVON
                if !self.invert {
                    self.invert = true;
                    self.dirty = true;
                }
            }
            0x28 => {
                // DISPOFF
                if self.display_on {
                    self.display_on = false;
                    self.dirty = true;
                }
            }
            0x29 => {
                // DISPON
                if !self.display_on {
                    self.display_on = true;
                    self.dirty = true;
                }
            }
            0x2C => {
                // RAMWR resets cursor to window origin.
                self.cursor_x = self.window_x0;
                self.cursor_y = self.window_y0;
                self.ramwr_pixels_written = 0;
            }
            0x3C => {
                // RAMWRC continues writing from the existing cursor position.
            }
            _ => {}
        }
    }

    /// Handles a single parameter or pixel data byte.
    pub fn write_data(&mut self, byte: u8) {
        match self.current_cmd {
            Some(0x2A) => {
                if (self.params_len as usize) < self.params_buf.len() {
                    self.params_buf[self.params_len as usize] = byte;
                    self.params_len += 1;
                }
                if self.params_len == 4 {
                    self.window_x0 = u16::from_be_bytes([self.params_buf[0], self.params_buf[1]]);
                    self.window_x1 = u16::from_be_bytes([self.params_buf[2], self.params_buf[3]]);
                    trace!("st7789.window.x = {}..{}", self.window_x0, self.window_x1);
                }
            }
            Some(0x2B) => {
                if (self.params_len as usize) < self.params_buf.len() {
                    self.params_buf[self.params_len as usize] = byte;
                    self.params_len += 1;
                }
                if self.params_len == 4 {
                    self.window_y0 = u16::from_be_bytes([self.params_buf[0], self.params_buf[1]]);
                    self.window_y1 = u16::from_be_bytes([self.params_buf[2], self.params_buf[3]]);
                    trace!("st7789.window.y = {}..{}", self.window_y0, self.window_y1);
                }
            }
            Some(0x2C | 0x3C) => {
                self.on_ramwr_data(byte);
            }
            Some(0x36) if self.params_len == 0 => {
                self.madctl = byte ^ self.madctl_xor;
                self.params_len = 1;
                trace!("st7789.madctl = 0x{:02x}", self.madctl);
            }
            Some(0x3A) if self.params_len == 0 => {
                self.colmod = match byte & 0x0F {
                    0x06 => ColorMode::Rgb666,
                    _ => ColorMode::Rgb565,
                };
                self.params_len = 1;
                trace!("st7789.colmod = {:?}", self.colmod);
            }
            _ => {}
        }
    }

    fn on_ramwr_data(&mut self, byte: u8) {
        let needed = match self.colmod {
            ColorMode::Rgb565 => 2,
            ColorMode::Rgb666 => 3,
        };
        if usize::from(self.pixel_buf_len) < self.pixel_buf.len() {
            self.pixel_buf[usize::from(self.pixel_buf_len)] = byte;
            self.pixel_buf_len += 1;
        }
        if self.pixel_buf_len < needed {
            return;
        }
        self.pixel_buf_len = 0;

        let bgr = (self.madctl & 0x08) != 0;
        let (pixel565, mut rgb) = match self.colmod {
            ColorMode::Rgb565 => {
                let raw = u16::from_be_bytes([self.pixel_buf[0], self.pixel_buf[1]]);
                (raw, rgb565_to_rgb888(raw))
            }
            ColorMode::Rgb666 => {
                let r = expand6(self.pixel_buf[0]);
                let g = expand6(self.pixel_buf[1]);
                let b = expand6(self.pixel_buf[2]);
                (rgb888_to_rgb565(r, g, b), [r, g, b])
            }
        };
        if bgr {
            rgb.swap(0, 2);
        }

        let (px, py) = self.map_cursor(self.cursor_x, self.cursor_y);
        let idx = usize::from(py) * usize::from(self.width) + usize::from(px);

        if let Some(cell) = self.framebuffer.get_mut(idx) {
            *cell = pixel565;
            if self.preview_enabled
                && let Some(px_out) = self.preview_rgba.get_mut(idx)
            {
                *px_out = u32::from(rgb[0])
                    | (u32::from(rgb[1]) << 8)
                    | (u32::from(rgb[2]) << 16)
                    | 0xFF00_0000;
            }
            self.dirty = true;
        }

        self.ramwr_pixels_written = self.ramwr_pixels_written.saturating_add(1);

        if self.cursor_x < self.window_x1 {
            self.cursor_x = self.cursor_x.saturating_add(1);
        } else {
            self.cursor_x = self.window_x0;
            if self.cursor_y < self.window_y1 {
                self.cursor_y = self.cursor_y.saturating_add(1);
            } else {
                self.cursor_y = self.window_y0;
                self.frame_id = self.frame_id.wrapping_add(1);
            }
        }
    }

    fn map_cursor(&self, x: u16, y: u16) -> (u16, u16) {
        let (mut px, mut py) = if (self.madctl & 0x20) != 0 {
            // MV: exchange row and column axes.
            (y, x)
        } else {
            (x, y)
        };
        let max_x = self.width.saturating_sub(1);
        let max_y = self.height.saturating_sub(1);
        px = px.min(max_x);
        py = py.min(max_y);
        if (self.madctl & 0x40) != 0 {
            // MX: mirror column order.
            px = max_x.saturating_sub(px);
        }
        if (self.madctl & 0x80) != 0 {
            // MY: mirror row order.
            py = max_y.saturating_sub(py);
        }
        (px, py)
    }

    fn render_pixel_u32(&self, idx: usize) -> u32 {
        if !self.display_on || self.sleep {
            return 0xFF00_0000;
        }
        let base = if self.preview_enabled {
            self.preview_rgba.get(idx).copied().unwrap_or(0xFF00_0000)
        } else {
            let p = self.framebuffer.get(idx).copied().unwrap_or(0);
            let mut rgb = rgb565_to_rgb888(p);
            if (self.madctl & 0x08) != 0 {
                rgb.swap(0, 2);
            }
            u32::from(rgb[0]) | (u32::from(rgb[1]) << 8) | (u32::from(rgb[2]) << 16) | 0xFF00_0000
        };
        if self.invert {
            let r = 0xFF - (base & 0xFF);
            let g = 0xFF - ((base >> 8) & 0xFF);
            let b = 0xFF - ((base >> 16) & 0xFF);
            r | (g << 8) | (b << 16) | 0xFF00_0000
        } else {
            base
        }
    }

    /// Renders the current display state as packed little-endian RGBA `u32` pixels (`[R, G, B, A]`).
    pub fn render_u32(&self) -> Vec<u32> {
        let len = usize::from(self.width) * usize::from(self.height);
        if !self.display_on || self.sleep {
            return vec![0xFF00_0000; len];
        }
        if self.preview_enabled && !self.invert {
            return self.preview_rgba.clone();
        }
        (0..len).map(|i| self.render_pixel_u32(i)).collect()
    }

    /// Renders the current display state as an RGBA8888 byte buffer (`4 * width * height` bytes).
    pub fn render_rgba(&self) -> Vec<u8> {
        let len = usize::from(self.width) * usize::from(self.height);
        let mut out = vec![0u8; len * 4];
        for (i, chunk) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let px = self.render_pixel_u32(i);
            chunk[0] = (px & 0xFF) as u8;
            chunk[1] = ((px >> 8) & 0xFF) as u8;
            chunk[2] = ((px >> 16) & 0xFF) as u8;
            chunk[3] = 0xFF;
        }
        out
    }

    /// Returns a newly rendered frame if any pixel or visual state changed since the last call.
    pub fn latest_frame(&mut self) -> Option<Vec<u32>> {
        if !self.dirty {
            return None;
        }
        self.dirty = false;
        Some(self.render_u32())
    }
}

/// ST7789 TFT LCD peripheral implementing [`SpiSlave`], [`GpioListener`], and [`ParallelDevice`].
#[derive(Debug)]
pub struct St7789 {
    core: St7789Core,
    cs: Option<PinMapping>,
    dc: PinMapping,
    res: Option<PinMapping>,
    cs_port: Option<char>,
    dc_port: Option<char>,
    res_port: Option<char>,
    res_high: bool,
}

impl St7789 {
    /// Legacy-compatible constructor matching existing runners.
    ///
    /// `spi_base`, `output_dir`, and `dump_frames` are ignored so the crate
    /// stays free of `unsafe` and `std::fs`. Prefer [`St7789::with_pins`] for
    /// new code.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        width: u16,
        height: u16,
        _spi_base: u64,
        cs: PinMapping,
        dc: PinMapping,
        res: Option<PinMapping>,
        output_dir: String,
        dump_frames: bool,
        preview_enabled: bool,
    ) -> Self {
        let mut core = St7789Core::new(width, height, output_dir, dump_frames, preview_enabled);
        core.cs_active = false;
        let cs_port = cs.normalized_port();
        let dc_port = dc.normalized_port();
        let res_port = res.as_ref().and_then(PinMapping::normalized_port);
        Self {
            core,
            cs: Some(cs),
            dc,
            res,
            cs_port,
            dc_port,
            res_port,
            res_high: true,
        }
    }

    /// Clean constructor with optional `cs` and `res` pins.
    ///
    /// When `cs` is `None`, the display starts selected (`cs_active = true`).
    pub fn with_pins(
        width: u16,
        height: u16,
        cs: Option<PinMapping>,
        dc: PinMapping,
        res: Option<PinMapping>,
    ) -> Self {
        let mut core = St7789Core::new(width, height, String::new(), false, true);
        core.cs_active = cs.is_none();
        let cs_port = cs.as_ref().and_then(PinMapping::normalized_port);
        let dc_port = dc.normalized_port();
        let res_port = res.as_ref().and_then(PinMapping::normalized_port);
        Self {
            core,
            cs,
            dc,
            res,
            cs_port,
            dc_port,
            res_port,
            res_high: true,
        }
    }

    /// Constructor for parallel FSMC/FMC usage without GPIO pin bindings.
    pub fn new_parallel(width: u16, height: u16) -> Self {
        Self::with_pins(width, height, None, PinMapping::new("", 0), None)
    }

    /// Sets an XOR mask applied to `MADCTL` (`0x36`) writes (e.g. `0x48` for ILI9341 panels).
    pub fn set_madctl_xor(&mut self, mask: u8) {
        self.core.madctl_xor = mask;
    }

    /// Returns a newly rendered frame if dirty, clearing the dirty flag.
    pub fn latest_frame(&mut self) -> Option<Vec<u32>> {
        self.core.latest_frame()
    }

    /// Renders the current display state as an RGBA8888 byte buffer.
    pub fn render_rgba(&self) -> Vec<u8> {
        self.core.render_rgba()
    }

    /// Returns a read-only slice of the RGB565 framebuffer.
    pub fn framebuffer(&self) -> &[u16] {
        &self.core.framebuffer
    }

    /// Display width in pixels.
    pub fn width(&self) -> u16 {
        self.core.width
    }

    /// Display height in pixels.
    pub fn height(&self) -> u16 {
        self.core.height
    }

    /// Pixels written during the current `RAMWR` sequence.
    pub fn pixels_written(&self) -> u32 {
        self.core.ramwr_pixels_written
    }

    /// Count of non-zero RGB565 pixels currently in the framebuffer.
    pub fn nonzero_pixels(&self) -> usize {
        self.core.framebuffer.iter().filter(|&&p| p != 0).count()
    }

    /// Returns `true` if the display is turned ON (`0x29`).
    pub fn is_display_on(&self) -> bool {
        self.core.display_on
    }

    /// Returns `true` if the controller is in sleep mode (`0x10`).
    pub fn is_sleeping(&self) -> bool {
        self.core.sleep
    }

    /// Returns `true` if color inversion (`0x21`) is enabled.
    pub fn is_inverted(&self) -> bool {
        self.core.invert
    }

    /// Returns the raw `MADCTL` (`0x36`) register value.
    pub fn madctl(&self) -> u8 {
        self.core.madctl
    }

    /// Returns the active color encoding (`0x3A`).
    pub fn colmod(&self) -> ColorMode {
        self.core.colmod
    }

    /// Resets protocol state while keeping GRAM contents.
    pub fn reset(&mut self) {
        self.core.reset_protocol();
    }

    fn handle_gpio_pin_change(&mut self, port: char, pin: u8, high: bool) {
        let pu = port.to_ascii_uppercase();
        if let Some(cs) = &self.cs
            && self.cs_port == Some(pu)
            && pin == cs.pin
        {
            self.core.cs_active = !high; // Active-low CS.
        }
        if self.dc_port == Some(pu) && pin == self.dc.pin {
            self.core.dc = high; // Active-high DC (HIGH = data, LOW = command).
        }
        if let Some(res) = &self.res
            && self.res_port == Some(pu)
            && pin == res.pin
        {
            if self.res_high && !high {
                trace!("st7789.hardware_reset (RESX falling edge)");
                self.core.hardware_reset();
            }
            self.res_high = high;
        }
    }
}

impl SpiSlave for St7789 {
    fn transfer(&mut self, mosi: u8) -> u8 {
        if !self.core.cs_active {
            return 0;
        }
        if self.core.dc {
            self.core.write_data(mosi);
        } else {
            trace!("st7789.cmd_write 0x{:02x}", mosi);
            self.core.write_command(mosi);
        }
        0
    }

    fn chip_select(&mut self, active: bool) {
        self.core.cs_active = active;
    }

    fn reset(&mut self) {
        self.core.reset_protocol();
    }

    fn poll_frame(&mut self) -> Option<FrameUpdate> {
        self.core.latest_frame().map(|pixels| FrameUpdate {
            width: self.core.width,
            height: self.core.height,
            pixels,
        })
    }

    fn gpio_pin_changed(&mut self, port: char, pin: u8, high: bool) {
        self.handle_gpio_pin_change(port, pin, high);
    }
}

impl GpioListener for St7789 {
    fn pin_changed(&mut self, port: char, pin: u8, high: bool) {
        self.handle_gpio_pin_change(port, pin, high);
    }
}

impl ParallelDevice for St7789 {
    fn write(&mut self, addr: u32, data: u32, width: AccessWidth) {
        // FSMC: address bit 0 encodes RS/DC (0 = command, 1 = data).
        let dc = (addr & 1) == 1;
        if dc {
            if width == AccessWidth::HalfWord && matches!(self.core.current_cmd, Some(0x2C | 0x3C))
            {
                let px = data as u16;
                self.core.write_data((px >> 8) as u8);
                self.core.write_data((px & 0xFF) as u8);
            } else {
                self.core.write_data((data & 0xFF) as u8);
            }
        } else {
            let byte = (data & 0xFF) as u8;
            trace!("st7789.cmd_write(FSMC) 0x{:02x}", byte);
            self.core.write_command(byte);
        }
    }

    fn read(&mut self, _addr: u32, _width: AccessWidth) -> u32 {
        0
    }

    fn reset(&mut self) {
        self.core.reset_protocol();
    }

    fn poll_frame(&mut self) -> Option<FrameUpdate> {
        self.core.latest_frame().map(|pixels| FrameUpdate {
            width: self.core.width,
            height: self.core.height,
            pixels,
        })
    }
}

fn expand6(v: u8) -> u8 {
    let top = v & 0xFC;
    top | (top >> 6)
}

fn rgb565_to_rgb888(p: u16) -> [u8; 3] {
    let r = (((p >> 11) & 0x1F) as u8) << 3;
    let g = (((p >> 5) & 0x3F) as u8) << 2;
    let b = ((p & 0x1F) as u8) << 3;
    [r | (r >> 5), g | (g >> 6), b | (b >> 5)]
}

fn rgb888_to_rgb565(r: u8, g: u8, b: u8) -> u16 {
    ((u16::from(r) >> 3) << 11) | ((u16::from(g) >> 2) << 5) | (u16::from(b) >> 3)
}
