#![no_std]
#![no_main]

use core::fmt::Write;
use core::sync::atomic::{AtomicU32, Ordering};
use esp_hal::delay::Delay;
use esp_hal::gpio::{Input, InputConfig, Level, Output, OutputConfig};
use esp_hal::i2c::master::{Config as I2cConfig, I2c};
use esp_hal::main;
use esp_hal::peripherals::TIMG0;
use esp_hal::time::{Duration, Instant};
use esp_hal::timer::Timer;
use esp_hal::timer::timg::TimerGroup;
use esp_hal::uart::{Config as UartConfig, Uart};

const RESULT_ADDR: *mut u32 = 0x4086_0000 as *mut u32;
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
        unsafe { core::arch::asm!("wfi") };
    }
}

fn finish(fail_mask: u32) -> ! {
    let code = if fail_mask == 0 {
        0xCAFE_C602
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
    let mut uart = Uart::new(peripherals.UART0, UartConfig::default()).unwrap();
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

    // 2. I2C0 write (SSD1306 @ 0x3C)
    let mut i2c = I2c::new(peripherals.I2C0, I2cConfig::default()).unwrap();
    let mut i2c_ok = true;
    if i2c.write(0x3C, &[0x00, 0xAF]).is_err() {
        i2c_ok = false;
        fail |= 1 << 1;
    }
    if i2c.write(0x3C, &[0x40, 0xAA, 0x55, 0xFF]).is_err() {
        i2c_ok = false;
        fail |= 1 << 1;
    }

    // 3. Delay + Instant monotonic timing check (2ms)
    let t0 = Instant::now();
    Delay::new().delay_millis(2);
    let elapsed_us = t0.elapsed().as_micros();
    if !(1_000..=10_000).contains(&elapsed_us) {
        fail |= 1 << 2;
    }

    // 4. TIMG0 periodic alarm IRQ via PLIC_MX + WFI wake
    let timg0 = TimerGroup::new(peripherals.TIMG0);
    let timer = timg0.timer0;
    timer.set_interrupt_handler(timg0_handler);
    timer.load_value(Duration::from_millis(1)).unwrap();
    timer.enable_auto_reload(true);
    timer.enable_interrupt(true);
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
        fail |= 1 << 3;
    }

    if fail == 0 {
        let _ = write!(
            uart,
            "HAL_C6_EXT:I2C={}:TIMG_IRQ={timg_irqs}:US={elapsed_us}:PASS\n",
            i2c_ok as u8
        );
    } else {
        let _ = write!(
            uart,
            "HAL_C6_EXT:I2C={}:TIMG_IRQ={timg_irqs}:US={elapsed_us}:FAIL={fail:#x}\n",
            i2c_ok as u8
        );
    }
    let _ = uart.flush();
    finish(fail);
}
