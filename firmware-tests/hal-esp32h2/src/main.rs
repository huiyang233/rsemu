#![no_std]
#![no_main]

use core::fmt::Write;
use esp_hal::delay::Delay;
use esp_hal::gpio::{Input, InputConfig, Level, Output, OutputConfig};
use esp_hal::i2c::master::{Config as I2cConfig, I2c};
use esp_hal::main;
use esp_hal::spi::Mode;
use esp_hal::spi::master::{Config as SpiConfig, Spi};
use esp_hal::time::{Instant, Rate};
use esp_hal::uart::{Config as UartConfig, Uart};

// Safely below top of 320 KB RAM (0x4080_0000..0x4085_0000).
const RESULT_ADDR: *mut u32 = 0x4084_0000 as *mut u32;

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    unsafe {
        core::ptr::write_volatile(RESULT_ADDR, 0xDEAD_BAD0);
    }
    loop {
        unsafe { core::arch::asm!("wfi") };
    }
}

fn finish(fail_mask: u32) -> ! {
    let code = if fail_mask == 0 {
        0xCAFE_00B2
    } else {
        0xDEAD_0000 | (fail_mask & 0xFFFF)
    };
    unsafe {
        core::ptr::write_volatile(RESULT_ADDR, code);
        core::ptr::write_volatile(RESULT_ADDR.add(1), fail_mask);
        core::arch::asm!(
            "mv a0, {code}",
            "mv a1, {fail}",
            code = in(reg) code,
            fail = in(reg) fail_mask,
        );
    }
    loop {
        unsafe { core::arch::asm!("wfi") };
    }
}

#[main]
fn main() -> ! {
    let peripherals = esp_hal::init(esp_hal::Config::default());
    let mut fail = 0u32;

    // 1. GPIO output + input
    let mut led = Output::new(peripherals.GPIO8, Level::Low, OutputConfig::default());
    let btn = Input::new(peripherals.GPIO3, InputConfig::default());
    led.set_high();
    led.set_low();
    led.set_high();
    if btn.is_low() {
        fail |= 1 << 0;
    }

    // 2. UART0 TX/RX @ 115200
    let mut uart = Uart::new(peripherals.UART0, UartConfig::default()).unwrap();
    let _ = uart.write_str("HAL_H2:");
    let mut rx_buf = [0u8; 2];
    if uart.read(&mut rx_buf).is_err() || rx_buf != *b"OK" {
        fail |= 1 << 1;
    }
    let _ = uart.write_str("RX=");
    let _ = core::str::from_utf8(&rx_buf).map(|s| uart.write_str(s));

    // 3. SPI2 loopback (xor 0xFF)
    let mut spi = Spi::new(
        peripherals.SPI2,
        SpiConfig::default()
            .with_frequency(Rate::from_mhz(4))
            .with_mode(Mode::_0),
    )
    .unwrap();
    let mut spi_buf = [0xA5u8, 0x5A, 0x12, 0x34];
    if spi.transfer(&mut spi_buf).is_err() || spi_buf != [0x5Au8, 0xA5, 0xED, 0xCB] {
        fail |= 1 << 2;
    }

    // 4. I2C0 write (SSD1306 @ 0x3C)
    let mut i2c = I2c::new(peripherals.I2C0, I2cConfig::default()).unwrap();
    if i2c.write(0x3C, &[0x00, 0xAF]).is_err() {
        fail |= 1 << 3;
    }
    if i2c.write(0x3C, &[0x40, 0xAA, 0x55, 0xFF]).is_err() {
        fail |= 1 << 3;
    }

    // 5. Delay + Instant monotonic timing check (2ms @ 32MHz XTAL / 96MHz CPU)
    let t0 = Instant::now();
    Delay::new().delay_millis(2);
    let elapsed_us = t0.elapsed().as_micros();
    if !(1_000..=10_000).contains(&elapsed_us) {
        fail |= 1 << 4;
    }

    if fail == 0 {
        let _ = write!(uart, ":US={elapsed_us}:PASS\n");
    } else {
        let _ = write!(uart, ":US={elapsed_us}:FAIL={fail:#x}\n");
    }
    let _ = uart.flush();
    finish(fail);
}
