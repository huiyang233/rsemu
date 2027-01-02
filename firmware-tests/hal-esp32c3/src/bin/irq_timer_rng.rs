#![no_std]
#![no_main]

use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use esp_hal::delay::Delay;
use esp_hal::efuse;
use esp_hal::interrupt::software::SoftwareInterrupt;
use esp_hal::main;
use esp_hal::peripherals::{SYSTEM, TIMG0};
use esp_hal::rng::Rng;
use esp_hal::time::{Duration, Instant};
use esp_hal::timer::Timer;
use esp_hal::timer::timg::TimerGroup;
use esp_hal::uart::{Config as UartConfig, Uart};

const RESULT_ADDR: *mut u32 = 0x3FCD_F000 as *mut u32;
static TIMG0_IRQS: AtomicU32 = AtomicU32::new(0);
static SWINT0_FIRED: AtomicBool = AtomicBool::new(false);

#[esp_hal::handler]
fn timg0_handler() {
    let cur = TIMG0_IRQS.load(Ordering::Relaxed);
    TIMG0_IRQS.store(cur.wrapping_add(1), Ordering::Release);
    // Clear T0 interrupt and reload/re-enable alarm so periodic ticks continue.
    let regs = TIMG0::regs();
    regs.int_clr().write(|w| w.t0().clear_bit_by_one());
    regs.t(0).config().modify(|_, w| w.alarm_en().set_bit());
}

#[esp_hal::handler]
fn swint0_handler() {
    SWINT0_FIRED.store(true, Ordering::Release);
    SYSTEM::regs()
        .cpu_intr_from_cpu(0)
        .write(|w| w.cpu_intr().clear_bit());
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
        0xCAFE_C302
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
    let mut uart = Uart::new(peripherals.UART0, UartConfig::default()).unwrap();
    let mut fail = 0u32;

    // 1. eFuse base MAC address check
    let mac = efuse::base_mac_address();
    if !is_valid_unicast_mac(mac.as_bytes()) {
        fail |= 1 << 0;
    }

    // 2. Hardware RNG check: two consecutive non-zero distinct u32 words
    let rng = Rng::new();
    let r0 = rng.random();
    let r1 = rng.random();
    if r0 == 0 || r1 == 0 || r0 == r1 {
        fail |= 1 << 1;
    }

    // 3. Instant + Delay virtual-time accuracy check (2ms)
    let t0 = Instant::now();
    Delay::new().delay_millis(2);
    let elapsed_us = t0.elapsed().as_micros();
    if !(1_000..=10_000).contains(&elapsed_us) {
        fail |= 1 << 2;
    }

    // 4. SoftwareInterrupt (FROM_CPU_INTR0, IRQ 50) raise/dispatch/clear
    let mut swint0: SoftwareInterrupt<'_, 0> = SoftwareInterrupt::new(peripherals.FROM_CPU_INTR0);
    swint0.set_interrupt_handler(swint0_handler);
    unsafe {
        core::arch::asm!("csrrsi zero, mstatus, 8");
    }
    swint0.raise();
    let mut spins = 0u32;
    while !SWINT0_FIRED.load(Ordering::Acquire) && spins < 10_000 {
        spins += 1;
        core::hint::spin_loop();
    }
    swint0.reset();
    let swint_ok = SWINT0_FIRED.load(Ordering::Acquire);
    if !swint_ok {
        fail |= 1 << 3;
    }

    // 5. TIMG0 periodic alarm IRQ (1ms) + WFI wake
    let timg0 = TimerGroup::new(peripherals.TIMG0);
    let timer = timg0.timer0;
    timer.set_interrupt_handler(timg0_handler);
    timer.load_value(Duration::from_millis(1)).unwrap();
    timer.enable_auto_reload(true);
    timer.enable_interrupt(true);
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
        fail |= 1 << 4;
    }

    if fail == 0 {
        let _ = write!(
            uart,
            "HAL_C3_IRQ:TIMG={timg_irqs}:SWINT={}:MAC={mac}:RNG=OK:US={elapsed_us}:PASS\n",
            swint_ok as u8
        );
    } else {
        let _ = write!(
            uart,
            "HAL_C3_IRQ:TIMG={timg_irqs}:SWINT={}:MAC={mac}:R0={r0:#x}:R1={r1:#x}:US={elapsed_us}:FAIL={fail:#x}\n",
            swint_ok as u8
        );
    }
    let _ = uart.flush();
    finish(fail);
}
