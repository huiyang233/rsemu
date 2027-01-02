#![no_std]
#![no_main]
#![feature(asm_experimental_arch)]

use core::fmt::Write;
use core::sync::atomic::{AtomicU32, Ordering};
use esp_hal::delay::Delay;
use esp_hal::gpio::{Input, InputConfig, Level, Output, OutputConfig};
use esp_hal::main;
use esp_hal::peripherals::TIMG0;
use esp_hal::rng::Rng;
use esp_hal::spi::Mode;
use esp_hal::spi::master::{Config as SpiConfig, Spi};
use esp_hal::time::{Duration, Instant, Rate};
use esp_hal::timer::Timer;
use esp_hal::timer::timg::TimerGroup;
use esp_hal::uart::{Config as UartConfig, Uart};

const RESULT_ADDR: *mut u32 = 0x3FCF_F000 as *mut u32;
static TIMG0_IRQS: AtomicU32 = AtomicU32::new(0);

#[esp_hal::handler]
fn timg0_handler() {
    TIMG0_IRQS.fetch_add(1, Ordering::AcqRel);
    let regs = TIMG0::regs();
    regs.int_clr().write(|w| w.t0().clear_bit_by_one());
    regs.t(0).config().modify(|_, w| w.alarm_en().set_bit());
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    unsafe {
        core::ptr::write_volatile(RESULT_ADDR, 0xDEAD_BAD0);
    }
    loop {
        unsafe { core::arch::asm!("waiti 0") };
    }
}

fn finish(fail_mask: u32) -> ! {
    let code = if fail_mask == 0 {
        0xCAFE_5301
    } else {
        0xDEAD_0000 | (fail_mask & 0xFFFF)
    };
    unsafe {
        core::ptr::write_volatile(RESULT_ADDR, code);
        core::ptr::write_volatile(RESULT_ADDR.add(1), fail_mask);
    }
    loop {
        unsafe { core::arch::asm!("waiti 0") };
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
    let _ = uart.write_str("HAL_S3_PERIPH:");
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

    // 4. Hardware RNG check
    let rng = Rng::new();
    let r0 = rng.random();
    let r1 = rng.random();
    if r0 == 0 || r1 == 0 || r0 == r1 {
        fail |= 1 << 3;
    }

    // 5. Delay + Instant monotonic timing check (2ms)
    let t0 = Instant::now();
    Delay::new().delay_millis(2);
    let elapsed_us = t0.elapsed().as_micros();
    if !(1_000..=10_000).contains(&elapsed_us) {
        fail |= 1 << 4;
    }

    // 6. TIMG0 periodic alarm IRQ (1ms) + WAITI wake
    let timg0 = TimerGroup::new(peripherals.TIMG0);
    let timer = timg0.timer0;
    timer.set_interrupt_handler(timg0_handler);
    timer.load_value(Duration::from_millis(1)).unwrap();
    timer.enable_auto_reload(true);
    timer.enable_interrupt(true);
    timer.start();

    let mut waits = 0u32;
    while TIMG0_IRQS.load(Ordering::Acquire) < 3 && waits < 20 {
        waits += 1;
        unsafe { core::arch::asm!("waiti 0") };
    }
    timer.stop();
    timer.enable_interrupt(false);
    let timg_irqs = TIMG0_IRQS.load(Ordering::Acquire);
    if timg_irqs < 3 {
        fail |= 1 << 5;
    }

    if fail == 0 {
        let _ = write!(uart, ":RNG=OK:TIMG={timg_irqs}:US={elapsed_us}:PASS\n");
    } else {
        let _ = write!(
            uart,
            ":R0={r0:#x}:R1={r1:#x}:TIMG={timg_irqs}:US={elapsed_us}:FAIL={fail:#x}\n"
        );
    }
    let _ = uart.flush();
    finish(fail);
}
