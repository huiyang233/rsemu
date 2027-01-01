use rsemu_core::{
    AccessWidth, AnalogSource, GpioListener, I2cSlave, ParallelDevice, SpiSlave, UartDevice,
};
use rsemu_peripherals::{
    Button, I2cBusMux, I2cEeprom, Led, LoopbackSpi, PeripheralConfig, PinMapping, Potentiometer,
    SharedDevice, SpiBusMux, SpiFlash, Ssd1306I2c, St7789, Tmp102, VirtualUart, display::ColorMode,
};
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------
// SSD1306 tests
// ---------------------------------------------------------------------------

fn ssd1306_send_cmds(dev: &mut Ssd1306I2c, cmds: &[u8]) {
    assert!(I2cSlave::address(dev, 0x3C, false));
    dev.write_byte(0x00); // Co=0, D/C#=0 (command stream)
    for &c in cmds {
        dev.write_byte(c);
    }
    dev.stop();
}

fn ssd1306_send_data(dev: &mut Ssd1306I2c, data: &[u8]) {
    assert!(I2cSlave::address(dev, 0x3C, false));
    dev.write_byte(0x40); // Co=0, D/C#=1 (data stream)
    for &b in data {
        dev.write_byte(b);
    }
    dev.stop();
}

#[test]
fn ssd1306_column_and_page_window_can_reexpand() {
    let mut d = Ssd1306I2c::with_address(128, 64, 0x3C);

    // Narrow the window to cols 10..=20, pages 1..=2.
    ssd1306_send_cmds(&mut d, &[0x20, 0x00, 0x21, 10, 20, 0x22, 1, 2]);
    // Re-expand back to full screen cols 0..=127, pages 0..=7.
    ssd1306_send_cmds(&mut d, &[0x21, 0, 127, 0x22, 0, 7]);

    // Write 128 bytes across page 0; col 127 must land at index 127 (not wrap at 20).
    let mut payload = vec![0u8; 128];
    payload[0] = 0x01;
    payload[127] = 0x80;
    ssd1306_send_data(&mut d, &payload);
    assert_eq!(d.framebuffer()[0], 0x01);
    assert_eq!(d.framebuffer()[127], 0x80);

    // Write a byte on page 7, col 0 via full-range window.
    ssd1306_send_cmds(&mut d, &[0x21, 0, 127, 0x22, 7, 7]);
    ssd1306_send_data(&mut d, &[0xAA]);
    assert_eq!(d.framebuffer()[7 * 128], 0xAA);
}

#[test]
fn ssd1306_co_continuation_bit_interleaves_cmd_and_data() {
    let mut d = Ssd1306I2c::with_address(128, 64, 0x3C);

    assert!(I2cSlave::address(&mut d, 0x3C, false));
    // Multi-byte command sent with Co=1 (0x80) before every byte:
    // Horizontal addressing (0x20, 0x00) and column window 5..=6 (0x21, 5, 6).
    for b in [0x80, 0x20, 0x80, 0x00, 0x80, 0x21, 0x80, 5, 0x80, 6] {
        d.write_byte(b);
    }
    // Single data byte with Co=1, D/C#=1 (0xC0), then contrast cmd (0x80, 0x81, 0x80, 0x55),
    // then streaming data (0x40, 0x0F).
    for b in [0xC0, 0xF0, 0x80, 0x81, 0x80, 0x55, 0x40, 0x0F] {
        d.write_byte(b);
    }
    d.stop();

    assert_eq!(d.framebuffer()[5], 0xF0);
    assert_eq!(d.framebuffer()[6], 0x0F);
    assert_eq!(d.contrast(), 0x55);
}

#[test]
fn ssd1306_dirty_tracking_never_masks_final_pixels() {
    let mut d = Ssd1306I2c::with_address(128, 64, 0x3C);
    assert!(d.latest_frame().is_none());

    // First write sets pixel (0, 0).
    ssd1306_send_data(&mut d, &[0x01]);
    // Second write sets pixel (1, 0) BEFORE latest_frame() is polled.
    ssd1306_send_data(&mut d, &[0x02]);

    let frame = d.latest_frame().expect("dirty frame expected");
    assert_eq!(frame[0], 0xFFFF_FFFF); // (0, 0)
    assert_eq!(frame[128 + 1], 0xFFFF_FFFF); // (1, 1)

    // Subsequent poll without mutations returns None.
    assert!(d.latest_frame().is_none());
}

#[test]
fn ssd1306_display_commands_and_reset() {
    let mut d = Ssd1306I2c::with_address(16, 16, 0x3C);
    ssd1306_send_data(&mut d, &[0x01]); // pixel (0, 0) ON

    // Display OFF -> all black
    ssd1306_send_cmds(&mut d, &[0xAE]);
    assert!(!d.is_display_on());
    let off = d.latest_frame().expect("expected frame on AE");
    assert!(off.iter().all(|&p| p == 0xFF00_0000));

    // Display ON -> pixel (0, 0) visible
    ssd1306_send_cmds(&mut d, &[0xAF]);
    assert!(d.is_display_on());
    let on = d.latest_frame().expect("expected frame on AF");
    assert_eq!(on[0], 0xFFFF_FFFF);
    assert_eq!(on[1], 0xFF00_0000);

    // Inverse display (0xA7)
    ssd1306_send_cmds(&mut d, &[0xA7]);
    assert!(d.is_inverse());
    let inv = d.render_rgba();
    assert_eq!(&inv[0..4], &[0, 0, 0, 255]);
    assert_eq!(&inv[4..8], &[255, 255, 255, 255]);
    ssd1306_send_cmds(&mut d, &[0xA6]);

    // Entire display ON (0xA5)
    ssd1306_send_cmds(&mut d, &[0xA5]);
    let all_on = d.latest_frame().expect("expected frame on A5");
    assert!(all_on.iter().all(|&p| p == 0xFFFF_FFFF));
    ssd1306_send_cmds(&mut d, &[0xA4]);

    // Segment remap (0xA1) flips horizontally: (0,0) -> (15,0)
    ssd1306_send_cmds(&mut d, &[0xA1]);
    let hflip = d.latest_frame().expect("expected frame on A1");
    assert_eq!(hflip[15], 0xFFFF_FFFF);
    assert_eq!(hflip[0], 0xFF00_0000);

    // COM scan decrement (0xC8) flips vertically: (15,0) -> (15,15)
    ssd1306_send_cmds(&mut d, &[0xC8]);
    let hvflip = d.latest_frame().expect("expected frame on C8");
    assert_eq!(hvflip[15 * 16 + 15], 0xFFFF_FFFF);

    // Reset orientation & test display start line (0x41 -> row 1 shown at row 0)
    ssd1306_send_cmds(&mut d, &[0xA0, 0xC0]);
    ssd1306_send_data(&mut d, &[0x02]); // col 1, row 1
    ssd1306_send_cmds(&mut d, &[0x41]);
    let shifted = d.latest_frame().expect("expected frame on start line");
    assert_eq!(shifted[1], 0xFFFF_FFFF); // col 1, row 0

    // Reset clears GDDRAM and counters
    d.reset();
    assert_eq!(d.nonzero_bytes(), 0);
    assert_eq!(d.data_bytes_written(), 0);
    assert_eq!(d.contrast(), 0x7F);
}

// ---------------------------------------------------------------------------
// ST7789 tests
// ---------------------------------------------------------------------------

fn st7789_spi_cmd(d: &mut St7789, cmd: u8) {
    d.pin_changed('A', 2, false); // DC low = command
    d.transfer(cmd);
}

fn st7789_spi_data(d: &mut St7789, bytes: &[u8]) {
    d.pin_changed('A', 2, true); // DC high = data
    for &b in bytes {
        d.transfer(b);
    }
}

#[test]
fn st7789_commands_madctl_colmod_ramwrc_and_reset_pin() {
    let mut d = St7789::with_pins(
        4,
        4,
        None, // No CS pin -> defaults to selected
        PinMapping::new("A", 2),
        Some(PinMapping::new("A", 3)),
    );

    // RGB565 write via RAMWR, then continue via RAMWRC.
    st7789_spi_cmd(&mut d, 0x2C);
    st7789_spi_data(&mut d, &[0xF8, 0x00]); // Pure red at (0,0)
    st7789_spi_cmd(&mut d, 0x3C); // Continue without resetting cursor
    st7789_spi_data(&mut d, &[0x00, 0x1F]); // Pure blue at (1,0)

    let rgba = d.render_rgba();
    assert_eq!(&rgba[0..4], &[0xFF, 0x00, 0x00, 0xFF]);
    assert_eq!(&rgba[4..8], &[0x00, 0x00, 0xFF, 0xFF]);

    // INVON swaps RGB -> inverted colors.
    st7789_spi_cmd(&mut d, 0x21);
    assert!(d.is_inverted());
    let inv = d.render_rgba();
    assert_eq!(&inv[0..4], &[0x00, 0xFF, 0xFF, 0xFF]);
    st7789_spi_cmd(&mut d, 0x20);
    assert!(!d.is_inverted());

    // DISPOFF and SLPIN both output black.
    st7789_spi_cmd(&mut d, 0x28);
    assert!(!d.is_display_on());
    assert!(
        d.latest_frame()
            .expect("frame on DISPOFF")
            .iter()
            .all(|&p| p == 0xFF00_0000)
    );
    st7789_spi_cmd(&mut d, 0x29);
    assert!(d.is_display_on());

    st7789_spi_cmd(&mut d, 0x10);
    assert!(d.is_sleeping());
    assert!(
        d.latest_frame()
            .expect("frame on SLPIN")
            .iter()
            .all(|&p| p == 0xFF00_0000)
    );
    st7789_spi_cmd(&mut d, 0x11);
    assert!(!d.is_sleeping());

    // MADCTL: MX (0x40) | MY (0x80) | BGR (0x08)
    st7789_spi_cmd(&mut d, 0x36);
    st7789_spi_data(&mut d, &[0xC8]);
    assert_eq!(d.madctl(), 0xC8);
    st7789_spi_cmd(&mut d, 0x2C);
    st7789_spi_data(&mut d, &[0xF8, 0x00]); // Red input -> BGR swaps to Blue at (3,3)
    let flipped = d.render_rgba();
    let corner = (3 * 4 + 3) * 4;
    assert_eq!(&flipped[corner..corner + 4], &[0x00, 0x00, 0xFF, 0xFF]);

    // COLMOD RGB666 (0x06) -> 3 bytes per pixel.
    st7789_spi_cmd(&mut d, 0x36);
    st7789_spi_data(&mut d, &[0x00]);
    st7789_spi_cmd(&mut d, 0x3A);
    st7789_spi_data(&mut d, &[0x66]);
    assert_eq!(d.colmod(), ColorMode::Rgb666);
    st7789_spi_cmd(&mut d, 0x2C);
    st7789_spi_data(&mut d, &[0x00, 0xFC, 0x00]); // Pure green
    let g = d.render_rgba();
    assert_eq!(&g[0..4], &[0x00, 0xFF, 0x00, 0xFF]);

    // SWRESET restores defaults.
    st7789_spi_cmd(&mut d, 0x01);
    assert_eq!(d.madctl(), 0);
    assert_eq!(d.colmod(), ColorMode::Rgb565);

    // Hardware RESX falling edge restores defaults.
    st7789_spi_cmd(&mut d, 0x21);
    assert!(d.is_inverted());
    d.pin_changed('A', 3, false); // falling edge
    assert!(!d.is_inverted());
}

#[test]
fn st7789_parallel_fsmc_halfword_rgb565() {
    let mut d = St7789::new_parallel(4, 4);
    ParallelDevice::write(&mut d, 0, 0x2C, AccessWidth::Byte); // RAMWR cmd
    // Write full 16-bit pure green (0x07E0) in one HalfWord write.
    ParallelDevice::write(&mut d, 1, 0x07E0, AccessWidth::HalfWord);
    assert_eq!(d.framebuffer()[0], 0x07E0);
    assert_eq!(d.pixels_written(), 1);
    let rgba = d.render_rgba();
    assert_eq!(&rgba[0..4], &[0x00, 0xFF, 0x00, 0xFF]);
}

#[test]
fn st7789_legacy_constructor_and_shared_device() {
    let disp = SharedDevice::new(St7789::new(
        8,
        8,
        0,
        PinMapping::new("A", 4),
        PinMapping::new("A", 2),
        None,
        String::new(),
        false,
        true,
    ));
    let mut spi = disp.clone();
    let mut gpio = disp.clone();

    gpio.pin_changed('a', 4, false); // CS active-low
    gpio.pin_changed('a', 2, false); // DC low
    spi.transfer(0x2C);
    gpio.pin_changed('a', 2, true); // DC high
    spi.transfer(0xFF);
    spi.transfer(0xFF);

    let frame = SpiSlave::poll_frame(&mut spi).expect("frame expected");
    assert_eq!(frame.pixels[0], 0xFFFF_FFFF);
}

// ---------------------------------------------------------------------------
// LED tests
// ---------------------------------------------------------------------------

#[test]
fn led_handle_and_callback() {
    let transitions = Arc::new(Mutex::new(Vec::<(String, bool)>::new()));
    let tx_cb = Arc::clone(&transitions);
    let mut led = Led::new("LD1".into(), PinMapping::new("c", 13), true).with_callback(Box::new(
        move |id, on| {
            if let Ok(mut log) = tx_cb.lock() {
                log.push((id.to_string(), on));
            }
        },
    ));
    let handle = led.handle();
    assert!(!handle.is_on());
    assert_eq!(led.id(), "LD1");
    assert_eq!(led.pin().pin, 13);

    led.pin_changed('C', 13, false); // active-low -> ON
    assert!(led.is_on());
    assert!(handle.is_on());
    led.pin_changed('C', 13, false); // duplicate -> ignored
    led.pin_changed('C', 13, true); // active-low -> OFF
    assert!(!handle.is_on());

    let log = transitions.lock().expect("lock poisoned");
    assert_eq!(*log, vec![("LD1".into(), true), ("LD1".into(), false)]);
}

// ---------------------------------------------------------------------------
// UART tests
// ---------------------------------------------------------------------------

#[test]
fn virtual_uart_bidirectional() {
    let mut uart = VirtualUart::new();
    let handle = uart.handle();

    uart.on_tx(b'H');
    uart.on_tx(b'i');
    assert_eq!(handle.tx_string(), "Hi");
    assert_eq!(handle.take_tx(), b"Hi".to_vec());
    assert_eq!(handle.tx_len(), 0);

    handle.push_rx(b"OK\n");
    assert_eq!(handle.rx_len(), 3);
    assert_eq!(uart.poll_rx(), Some(b'O'));
    assert_eq!(uart.poll_rx(), Some(b'K'));
    assert_eq!(uart.poll_rx(), Some(b'\n'));
    assert_eq!(uart.poll_rx(), None);

    handle.push_rx(b"X");
    UartDevice::reset(&mut uart);
    assert_eq!(uart.poll_rx(), None);
}

// ---------------------------------------------------------------------------
// SPI loopback, NOR flash, and bus mux tests
// ---------------------------------------------------------------------------

#[test]
fn spi_loopback_and_flash() {
    let mut lb = LoopbackSpi::new(0xFF);
    let h = lb.handle();
    assert_eq!(lb.transfer(0xA5), 0x5A);
    h.set_xor_mask(0x00);
    assert_eq!(lb.transfer(0x42), 0x42);
    assert_eq!(h.tx_bytes(), vec![0xA5, 0x42]);

    let mut flash = SpiFlash::new(8192).with_cs(Some(PinMapping::new("A", 4)));
    // JEDEC ID
    flash.pin_changed('A', 4, false);
    flash.transfer(0x9F);
    let id = [flash.transfer(0), flash.transfer(0), flash.transfer(0)];
    flash.pin_changed('A', 4, true);
    assert_eq!(id, flash.jedec_id());

    // Write Enable + Page Program wrapping at 256-byte boundary.
    flash.pin_changed('A', 4, false);
    flash.transfer(0x06);
    flash.pin_changed('A', 4, true);
    assert_eq!(flash.status_reg1() & 0x02, 0x02);

    flash.pin_changed('A', 4, false);
    flash.transfer(0x02);
    flash.transfer(0x00);
    flash.transfer(0x00);
    flash.transfer(0xFE);
    flash.transfer(0x11); // -> 0xFE
    flash.transfer(0x22); // -> 0xFF
    flash.transfer(0x33); // wraps -> 0x00
    flash.pin_changed('A', 4, true);
    assert_eq!(flash.status_reg1() & 0x02, 0x00); // WEL cleared

    // Read Data (0x03)
    flash.pin_changed('A', 4, false);
    flash.transfer(0x03);
    flash.transfer(0x00);
    flash.transfer(0x00);
    flash.transfer(0xFE);
    assert_eq!(flash.transfer(0), 0x11);
    assert_eq!(flash.transfer(0), 0x22);
    flash.pin_changed('A', 4, true);
    assert_eq!(flash.data()[0], 0x33);

    // Fast Read (0x0B) skips 1 dummy byte.
    flash.pin_changed('A', 4, false);
    flash.transfer(0x0B);
    flash.transfer(0x00);
    flash.transfer(0x00);
    flash.transfer(0x00);
    flash.transfer(0xFF); // dummy
    assert_eq!(flash.transfer(0), 0x33);
    flash.pin_changed('A', 4, true);

    // Sector Erase (0x20) restores sector 0 to 0xFF.
    flash.pin_changed('A', 4, false);
    flash.transfer(0x06);
    flash.pin_changed('A', 4, true);
    flash.pin_changed('A', 4, false);
    flash.transfer(0x20);
    flash.transfer(0x00);
    flash.transfer(0x00);
    flash.transfer(0xFE);
    flash.pin_changed('A', 4, true);
    assert_eq!(flash.data()[0], 0xFF);
    assert_eq!(flash.data()[0xFE], 0xFF);

    // Chip Erase (0xC7) clears sector 1 as well.
    flash.load_at(5000, &[0x12]);
    flash.pin_changed('A', 4, false);
    flash.transfer(0x06);
    flash.pin_changed('A', 4, true);
    flash.pin_changed('A', 4, false);
    flash.transfer(0xC7);
    flash.pin_changed('A', 4, true);
    assert_eq!(flash.data()[5000], 0xFF);
}

#[test]
fn spi_bus_mux_routes_by_cs() {
    let mut mux = SpiBusMux::new()
        .with_slave_cs(Box::new(LoopbackSpi::new(0x00)), PinMapping::new("A", 4))
        .with_slave_cs(Box::new(LoopbackSpi::new(0xFF)), PinMapping::new("A", 5));

    assert_eq!(mux.len(), 2);
    assert_eq!(mux.transfer(0x12), 0xFF); // Nothing selected

    mux.pin_changed('A', 4, false);
    assert_eq!(mux.transfer(0x12), 0x12);
    mux.pin_changed('A', 4, true);

    mux.pin_changed('A', 5, false);
    assert_eq!(mux.transfer(0x12), 0xED);
    mux.pin_changed('A', 5, true);
}

// ---------------------------------------------------------------------------
// I2C mux, EEPROM, and TMP102 tests
// ---------------------------------------------------------------------------

#[test]
fn i2c_mux_eeprom_and_tmp102() {
    let mut tmp = Tmp102::new(0x48);
    tmp.set_temperature_c(23.5);
    assert!((tmp.temperature_c() - 23.5).abs() < 1e-3);

    let mut mux = I2cBusMux::new()
        .with_slave(Box::new(I2cEeprom::new(0x50, 256)))
        .with_slave(Box::new(tmp))
        .with_slave(Box::new(Ssd1306I2c::with_address(128, 64, 0x3C)));

    // Write 3 bytes to EEPROM at addr 0x06 (wraps across 8-byte page boundary to 0x00).
    assert!(mux.address(0x50, false));
    mux.write_byte(0x06);
    mux.write_byte(0xAA);
    mux.write_byte(0xBB);
    mux.write_byte(0xCC);
    mux.stop();

    // Read back from addr 0x06 and 0x00.
    assert!(mux.address(0x50, false));
    mux.write_byte(0x06);
    assert!(mux.address(0x50, true));
    assert_eq!(mux.read_byte(), 0xAA);
    assert_eq!(mux.read_byte(), 0xBB);
    mux.stop();

    assert!(mux.address(0x50, false));
    mux.write_byte(0x00);
    assert!(mux.address(0x50, true));
    assert_eq!(mux.read_byte(), 0xCC);
    mux.stop();

    // Read TMP102 temperature (23.5 * 16 = 376 = 0x178, left-justified << 4 = 0x1780).
    assert!(mux.address(0x48, false));
    mux.write_byte(0x00);
    assert!(mux.address(0x48, true));
    let hi = mux.read_byte();
    let lo = mux.read_byte();
    mux.stop();
    let raw = (u16::from_be_bytes([hi, lo]) as i16) >> 4;
    assert_eq!(raw, 376);

    // Unknown address NACKs.
    assert!(!mux.address(0x77, false));
}

// ---------------------------------------------------------------------------
// Button, Potentiometer, and PeripheralConfig tests
// ---------------------------------------------------------------------------

#[test]
fn button_and_potentiometer() {
    let mut btn = Button::new("KEY1", PinMapping::new("A", 2), true);
    assert!(btn.is_active_low());
    assert!(!btn.is_pressed());
    assert!(btn.logic_level()); // pull-up idle HIGH
    btn.press();
    assert!(!btn.logic_level()); // pressed LOW
    btn.toggle();
    assert!(btn.logic_level());

    let mut pot = Potentiometer::new("RV1", PinMapping::new("A", 0), 3);
    let h = pot.handle();
    h.set_value(9999);
    assert_eq!(pot.sample(3), 4095);
    assert_eq!(pot.sample(0), 0);
    h.set_normalized(0.5);
    assert!((2047..=2048).contains(&pot.value()));
}

#[test]
fn peripheral_config_round_trip() {
    let cfg = PeripheralConfig::St7789Spi {
        width: 240,
        height: 320,
        spi: "SPI1".into(),
        cs: Some(PinMapping::new("A", 4)),
        dc: PinMapping::new("A", 2),
        res: None,
    };
    let debug_str = format!("{cfg:?}");
    assert!(debug_str.contains("SPI1"));
}
