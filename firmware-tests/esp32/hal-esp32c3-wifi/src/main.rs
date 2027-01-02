#![no_std]
#![no_main]

use core::fmt::Write;
use esp_hal::main;
use esp_hal::timer::timg::TimerGroup;
use esp_hal::uart::{Config as UartConfig, Uart};
use esp_radio::wifi::WifiController;

const RESULT_ADDR: *mut u32 = 0x3FCD_F000 as *mut u32;

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    unsafe {
        core::ptr::write_volatile(RESULT_ADDR, 0xDEAD_BAD0);
    }
    loop {
        unsafe { core::arch::asm!("wfi") };
    }
}

fn finish(code: u32) -> ! {
    unsafe {
        core::ptr::write_volatile(RESULT_ADDR, code);
        core::arch::asm!("mv a0, {code}", code = in(reg) code);
    }
    loop {
        unsafe { core::arch::asm!("wfi") };
    }
}

#[main]
fn main() -> ! {
    let peripherals = esp_hal::init(esp_hal::Config::default());
    let mut uart = Uart::new(peripherals.UART0, UartConfig::default()).unwrap();
    let _ = uart.write_str("WIFI_M1:INIT\n");
    let _ = uart.flush();

    esp_alloc::heap_allocator!(size: 64 * 1024);

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0, peripherals.FROM_CPU_INTR0);
    let _ = uart.write_str("WIFI_M1:RTOS_OK\n");
    let _ = uart.flush();

    match WifiController::new(peripherals.WIFI, Default::default()) {
        Ok(_controller) => {
            let _ = uart.write_str("WIFI_M1:WIFI_NEW_OK\n");
            let _ = uart.flush();
            finish(0xCAFE_01C3);
        }
        Err(e) => {
            let _ = write!(uart, "WIFI_M1:WIFI_ERR={e:?}\n");
            let _ = uart.flush();
            finish(0xDEAD_0001);
        }
    }
}
