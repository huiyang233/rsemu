#![no_std]
#![no_main]

use core::fmt::Write;
use core::sync::atomic::{AtomicBool, Ordering};
use esp_hal::efuse;
use esp_hal::interrupt::software::SoftwareInterrupt;
use esp_hal::main;
use esp_hal::peripherals::{FROM_CPU_INTR0, SYSTEM};
use esp_hal::rng::Rng;
use esp_hal::time::Instant;
use esp_hal::timer::Timer;
use esp_hal::timer::timg::TimerGroup;
use esp_hal::uart::{Config as UartConfig, Uart};

const RESULT_ADDR: *mut u32 = 0x3FCD_F000 as *mut u32;
static SWINT0_FIRED: AtomicBool = AtomicBool::new(false);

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
        0xCAFE_0123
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

    // 1. eFuse base MAC address check (locally administered unicast 02:00:00:12:34:56 in esp32c3.json)
    let mac = efuse::base_mac_address();
    if !is_valid_unicast_mac(mac.as_bytes()) {
        fail |= 1 << 0;
    }

    // 2. Hardware RNG check: two non-zero distinct u32 words
    let rng = Rng::new();
    let r0 = rng.random();
    let r1 = rng.random();
    if r0 == 0 || r1 == 0 || r0 == r1 {
        fail |= 1 << 1;
    }

    // 3. TIMG0 + Instant::now() monotonic advance check
    let timg0 = TimerGroup::new(peripherals.TIMG0);
    timg0.timer0.reset();
    timg0.timer0.start();
    let t0 = Instant::now();
    let g0 = timg0.timer0.now();
    for _ in 0..1_000 {
        core::hint::spin_loop();
    }
    let t1 = Instant::now();
    let g1 = timg0.timer0.now();
    if t1 < t0 || g1 < g0 {
        fail |= 1 << 2;
    }

    // 4. SoftwareInterrupt (FROM_CPU_INTR0, IRQ 50) raise/clear check
    let mut swint0: SoftwareInterrupt<'_, 0> = SoftwareInterrupt::new(peripherals.FROM_CPU_INTR0);
    swint0.set_interrupt_handler(swint0_handler);
    unsafe {
        core::arch::asm!("csrrsi zero, mstatus, 8");
    }
    swint0.raise();
    // Allow interrupt dispatch to complete and clear the flag via swint0_handler.
    let mut spins = 0u32;
    while !SWINT0_FIRED.load(Ordering::Acquire) && spins < 10_000 {
        spins += 1;
        core::hint::spin_loop();
    }
    swint0.reset();
    if !SWINT0_FIRED.load(Ordering::Acquire) {
        fail |= 1 << 3;
    }

    if fail == 0 {
        let _ = write!(uart, "HAL_C3_NETHW:MAC={mac}:RNG=OK:PASS\n");
    } else {
        let _ = write!(
            uart,
            "HAL_C3_NETHW:MAC={mac}:R0={r0:#x}:R1={r1:#x}:SWI={}:FAIL={fail:#x}\n",
            SWINT0_FIRED.load(Ordering::Acquire) as u8
        );
    }
    let _ = uart.flush();
    // Keep FROM_CPU_INTR0 type live in case future checks inspect it.
    let _ = core::mem::size_of::<FROM_CPU_INTR0<'_>>();
    finish(fail);
}
