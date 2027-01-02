#![no_std]
#![no_main]

use core::fmt::Write;
use core::sync::atomic::{AtomicU32, Ordering};
use esp_hal::delay::Delay;
use esp_hal::efuse;
use esp_hal::gpio::{Input, InputConfig, Level, Output, OutputConfig};
use esp_hal::i2c::master::{Config as I2cConfig, I2c};
use esp_hal::main;
use esp_hal::peripherals::TIMG0;
use esp_hal::rng::Rng;
use esp_hal::spi::Mode;
use esp_hal::spi::master::{Config as SpiConfig, Spi};
use esp_hal::time::{Duration, Instant, Rate};
use esp_hal::timer::Timer;
use esp_hal::timer::timg::TimerGroup;
use esp_hal::uart::{Config as UartConfig, Uart};

// Safely at top of DRAM (0x3FCA_0000..0x3FCE_0000), outside code/stack.
const RESULT_ADDR: *mut u32 = 0x3FCD_F000 as *mut u32;
const PASS_MAGIC: u32 = 0xCAFE_00C2;
static TIMG0_IRQS: AtomicU32 = AtomicU32::new(0);

#[esp_hal::handler]
fn timg0_handler() {
    let cur = TIMG0_IRQS.load(Ordering::Relaxed);
    TIMG0_IRQS.store(cur.wrapping_add(1), Ordering::Release);
    // ESP32-C2 TRM (Timer Group): clear T0 interrupt and re-enable alarm for periodic ticks.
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
        // RISC-V Privileged Spec §3.3.3: Wait For Interrupt.
        unsafe { core::arch::asm!("wfi") };
    }
}

fn finish(fail_mask: u32) -> ! {
    let code = if fail_mask == 0 {
        PASS_MAGIC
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

fn is_valid_unicast_mac(mac: &[u8]) -> bool {
    mac.len() == 6 && mac.iter().any(|&b| b != 0) && (mac[0] & 0x01) == 0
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
    let _ = uart.write_str("HAL_C2:");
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

    // 5. SYSTIMER Instant + Delay (2ms)
    let t0 = Instant::now();
    Delay::new().delay_millis(2);
    let elapsed_us = t0.elapsed().as_micros();
    if !(1_000..=10_000).contains(&elapsed_us) {
        fail |= 1 << 4;
    }

    // 6. TIMG0 1ms periodic IRQ + WFI wake
    let timg0 = TimerGroup::new(peripherals.TIMG0);
    let timer = timg0.timer0;
    timer.set_interrupt_handler(timg0_handler);
    timer.load_value(Duration::from_millis(1)).unwrap();
    timer.enable_auto_reload(true);
    timer.enable_interrupt(true);
    // RISC-V Privileged Spec §3.1.6.1: enable global machine interrupts (mstatus.MIE = bit 3).
    unsafe {
        core::arch::asm!("csrrsi zero, mstatus, 8");
    }
    timer.start();

    let mut wfi_loops = 0u32;
    while TIMG0_IRQS.load(Ordering::Acquire) < 3 && wfi_loops < 20 {
        wfi_loops += 1;
        unsafe { core::arch::asm!("wfi") };
    }
    timer.stop();
    timer.enable_interrupt(false);
    let timg_irqs = TIMG0_IRQS.load(Ordering::Acquire);
    if timg_irqs < 3 {
        fail |= 1 << 5;
    }

    // 7. Hardware RNG: two distinct non-zero words
    let rng = Rng::new();
    let r0 = rng.random();
    let r1 = rng.random();
    if r0 == 0 || r1 == 0 || r0 == r1 {
        fail |= 1 << 6;
    }

    // 8. eFuse base MAC address
    let mac = efuse::base_mac_address();
    if !is_valid_unicast_mac(mac.as_bytes()) {
        fail |= 1 << 7;
    }

    if fail == 0 {
        let _ = write!(
            uart,
            ":TIMG={timg_irqs}:MAC={mac}:RNG=OK:US={elapsed_us}:PASS\n"
        );
    } else {
        let _ = write!(
            uart,
            ":TIMG={timg_irqs}:MAC={mac}:R0={r0:#x}:R1={r1:#x}:US={elapsed_us}:FAIL={fail:#x}\n"
        );
    }
    let _ = uart.flush();
    finish(fail);
}
