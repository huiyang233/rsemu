#![no_std]
#![no_main]
#![feature(asm_experimental_arch)]

use core::fmt::Write;
use core::ptr::addr_of_mut;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use esp_hal::main;
use esp_hal::system::{CpuControl, Stack};
use esp_hal::uart::{Config as UartConfig, Uart};

const RESULT_ADDR: *mut u32 = 0x3FCF_F000 as *mut u32;
const ITERATIONS_PER_CORE: u32 = 500;

static mut APP_CORE_STACK: Stack<8192> = Stack::new();
static SHARED_COUNTER: AtomicU32 = AtomicU32::new(0);
static CORE1_DONE: AtomicBool = AtomicBool::new(false);

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    unsafe {
        core::ptr::write_volatile(RESULT_ADDR, 0xDEAD_BAD0);
    }
    loop {
        unsafe { core::arch::asm!("waiti 0") };
    }
}

fn finish(code: u32) -> ! {
    unsafe {
        core::ptr::write_volatile(RESULT_ADDR, code);
    }
    loop {
        unsafe { core::arch::asm!("waiti 0") };
    }
}

#[main]
fn main() -> ! {
    let peripherals = esp_hal::init(esp_hal::Config::default());
    let mut uart = Uart::new(peripherals.UART0, UartConfig::default()).unwrap();
    let mut cpu_control = CpuControl::new(peripherals.CPU_CTRL);

    let _guard = cpu_control
        .start_app_core(unsafe { &mut *addr_of_mut!(APP_CORE_STACK) }, || {
            for _ in 0..ITERATIONS_PER_CORE {
                SHARED_COUNTER.fetch_add(1, Ordering::AcqRel);
            }
            CORE1_DONE.store(true, Ordering::Release);
        })
        .unwrap();

    for _ in 0..ITERATIONS_PER_CORE {
        SHARED_COUNTER.fetch_add(1, Ordering::AcqRel);
    }

    while !CORE1_DONE.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }

    let total = SHARED_COUNTER.load(Ordering::Acquire);
    let expected = ITERATIONS_PER_CORE * 2;
    if total == expected {
        let _ = uart.write_str("HAL_S3_SMP:PASS\n");
        let _ = uart.flush();
        finish(0xCAFE_53DC);
    } else {
        let _ = write!(uart, "HAL_S3_SMP:FAIL={total}\n");
        let _ = uart.flush();
        finish(0xDEAD_5300 | (total & 0xFF));
    }
}
