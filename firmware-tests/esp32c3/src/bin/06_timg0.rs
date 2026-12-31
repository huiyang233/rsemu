#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering};
use esp32c3_fw::*;

const T0_CONFIG: usize = TIMG0_BASE + 0x00;
const T0_LO: usize = TIMG0_BASE + 0x04;
const T0_HI: usize = TIMG0_BASE + 0x08;
const T0_UPDATE: usize = TIMG0_BASE + 0x0C;
const T0_ALARMLO: usize = TIMG0_BASE + 0x10;
const T0_ALARMHI: usize = TIMG0_BASE + 0x14;
const T0_LOADLO: usize = TIMG0_BASE + 0x18;
const T0_LOADHI: usize = TIMG0_BASE + 0x1C;
const T0_LOAD: usize = TIMG0_BASE + 0x20;
const WDT_CONFIG0: usize = TIMG0_BASE + 0x48;
const WDT_WPROTECT: usize = TIMG0_BASE + 0x64;
const TIMG_INT_ENA: usize = TIMG0_BASE + 0x70;
const TIMG_INT_RAW: usize = TIMG0_BASE + 0x74;
const TIMG_INT_ST: usize = TIMG0_BASE + 0x78;
const TIMG_INT_CLR: usize = TIMG0_BASE + 0x7C;

static T0_IRQ_COUNT: AtomicU32 = AtomicU32::new(0);

#[unsafe(no_mangle)]
extern "C" fn rsemu_on_trap(mcause: u32) {
    let st = reg_read32(TIMG_INT_ST);
    if (st & 1) != 0 {
        let n = T0_IRQ_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
        reg_write32(TIMG_INT_CLR, 1);
        reg_write32(T0_UPDATE, 1);
        let lo = reg_read32(T0_LO);
        mailbox_write(1, n);
        mailbox_write(2, mcause);
        mailbox_write(3, lo);
        reg_write32(UART0_BASE + 0x00, (b'0' + (n % 10) as u8) as u32);
    } else {
        reg_write32(TIMG_INT_CLR, st);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> ! {
    mailbox_write(0, 0x7100_0001);

    // 1. TIMG0 WDT write-protect check (key = 0x50D8_3AA1).
    reg_write32(WDT_WPROTECT, 0);
    reg_write32(WDT_CONFIG0, 0x8000_AAAA);
    let locked_val = reg_read32(WDT_CONFIG0);
    mailbox_write(4, locked_val); // expect 0

    reg_write32(WDT_WPROTECT, WDT_WKEY);
    reg_write32(WDT_CONFIG0, 0x8000_5555);
    let unlocked_val = reg_read32(WDT_CONFIG0);
    mailbox_write(5, unlocked_val); // expect 0x8000_5555

    reg_write32(WDT_WPROTECT, 0);
    reg_write32(WDT_CONFIG0, 0x1234_5678);
    let relocked_val = reg_read32(WDT_CONFIG0);
    mailbox_write(6, relocked_val); // expect 0x8000_5555

    // 2. Configure TIMG0 Timer0: APB=80MHz, divider=80 -> 1 MHz tick (1 us per tick).
    //    Count up (bit 30), auto-reload (bit 29), alarm_en (bit 10), en (bit 31).
    //    Reload value = 0, Alarm = 1000 -> 1 ms period.
    reg_write32(T0_LOADLO, 0);
    reg_write32(T0_LOADHI, 0);
    reg_write32(T0_LOAD, 1);
    reg_write32(T0_ALARMLO, 1000);
    reg_write32(T0_ALARMHI, 0);
    reg_write32(TIMG_INT_CLR, 1);

    install_direct_trap();
    int_matrix_route(INT_SRC_TIMG0_T0, 6, 4);
    reg_write32(TIMG_INT_ENA, 1);

    let cfg = (1u32 << 31) | (1u32 << 30) | (1u32 << 29) | (80u32 << 13) | (1u32 << 10);
    reg_write32(T0_CONFIG, cfg);
    csr_enable_mie();

    // Quick latch check before sleeping.
    reg_write32(T0_UPDATE, 1);
    let hi0 = reg_read32(T0_HI);
    let lo0 = reg_read32(T0_LO);
    mailbox_write(7, hi0);
    mailbox_write(8, lo0);

    loop {
        wfi();
        mailbox_write(9, reg_read32(TIMG_INT_RAW));
    }
}
