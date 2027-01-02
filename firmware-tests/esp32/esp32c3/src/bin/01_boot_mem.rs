#![no_std]
#![no_main]

use esp32c3_fw::*;

static mut INIT_DATA_WORD: u32 = 0x1234_5678;
static mut INIT_DATA_BYTES: [u8; 4] = [0xAA, 0xBB, 0xCC, 0xDD];
static mut BSS_WORD: u32 = 0;
static mut BSS_BUF: [u32; 8] = [0; 8];

#[unsafe(no_mangle)]
extern "C" fn rsemu_on_trap(_mcause: u32) {}

#[inline(never)]
fn recursive_fib(n: u32) -> u32 {
    if n <= 1 {
        n
    } else {
        recursive_fib(n - 1).wrapping_add(recursive_fib(n - 2))
    }
}

#[inline(never)]
fn stack_frame_test(a: u32, b: u32, c: u32, d: u32) -> u32 {
    let mut local = [0u32; 8];
    let mut i = 0;
    while i < 8 {
        local[i] = (a ^ b).wrapping_add((i as u32) * c).wrapping_sub(d);
        i += 1;
    }
    let mut sum = 0u32;
    i = 0;
    while i < 8 {
        sum = sum.wrapping_add(unsafe { core::ptr::read_volatile(&local[i]) });
        i += 1;
    }
    sum
}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> ! {
    let mut pass = 0u32;
    let mut fail = 0u32;

    uart_puts("TEST:01_boot_mem\n");

    // 1. Verify PC is in IRAM (0x4038_0000..0x403E_0000) and SP in DRAM (0x3FC8_0000..0x3FCE_0000).
    let pc = main as *const () as usize as u32;
    let sp: u32;
    unsafe { core::arch::asm!("mv {0}, sp", out(reg) sp) };
    if check("pc_in_iram", pc >= 0x4038_0000 && pc < 0x403E_0000, pc, 0x4038_0000) {
        pass += 1;
    } else {
        fail += 1;
    }
    if check("sp_in_dram", sp >= 0x3FC8_0000 && sp < 0x3FCE_0000, sp, 0x3FC9_8000) {
        pass += 1;
    } else {
        fail += 1;
    }

    // 2. Verify initialized .data segment loaded into DRAM.
    let d0 = unsafe { core::ptr::read_volatile(&raw const INIT_DATA_WORD) };
    if check("data_init_word", d0 == 0x1234_5678, d0, 0x1234_5678) {
        pass += 1;
    } else {
        fail += 1;
    }
    let db = unsafe { core::ptr::read_volatile(&raw const INIT_DATA_BYTES) };
    let db_ok = db == [0xAA, 0xBB, 0xCC, 0xDD];
    if check("data_init_bytes", db_ok, u32::from_le_bytes(db), 0xDDCC_BBAA) {
        pass += 1;
    } else {
        fail += 1;
    }

    // 3. Verify zeroed .bss segment.
    let b0 = unsafe { core::ptr::read_volatile(&raw const BSS_WORD) };
    let mut bss_all_zero = b0 == 0;
    for i in 0..8 {
        if unsafe { core::ptr::read_volatile(&raw const BSS_BUF[i]) } != 0 {
            bss_all_zero = false;
        }
    }
    if check("bss_zeroed", bss_all_zero, b0, 0) {
        pass += 1;
    } else {
        fail += 1;
    }

    // 4. DRAM 32/16/8-bit R/W test at 0x3FC8_F100.
    let scratch = 0x3FC8_F100usize;
    reg_write32(scratch, 0xDEAD_BEEF);
    let r32 = reg_read32(scratch);
    if check("dram_rw32", r32 == 0xDEAD_BEEF, r32, 0xDEAD_BEEF) {
        pass += 1;
    } else {
        fail += 1;
    }
    reg_write16(scratch + 2, 0xCAFE);
    let r16_check = reg_read32(scratch);
    if check("dram_rw16", r16_check == 0xCAFE_BEEF, r16_check, 0xCAFE_BEEF) {
        pass += 1;
    } else {
        fail += 1;
    }
    reg_write8(scratch + 1, 0x55);
    let r8_check = reg_read32(scratch);
    if check("dram_rw8", r8_check == 0xCAFE_55EF, r8_check, 0xCAFE_55EF) {
        pass += 1;
    } else {
        fail += 1;
    }

    // 5. IRAM writable data test at 0x403A_0000 (far from code).
    let iram_scratch = 0x403A_0000usize;
    reg_write32(iram_scratch, 0xA5A5_5A5A);
    let ir = reg_read32(iram_scratch);
    if check("iram_rw32", ir == 0xA5A5_5A5A, ir, 0xA5A5_5A5A) {
        pass += 1;
    } else {
        fail += 1;
    }

    // 6. Nested/recursive function calls & stack frame integrity.
    let fib10 = recursive_fib(10);
    if check("recursive_fib10", fib10 == 55, fib10, 55) {
        pass += 1;
    } else {
        fail += 1;
    }
    let sf = stack_frame_test(0x1111_2222, 0x3333_4444, 7, 13);
    // expected: sum_{i=0..8} ((0x22226666) + 7*i - 13) = 8*0x22226666 + 7*28 - 104 = 0x1113_3330 + 92 = 0x1113_338C
    let exp_sf = (0x1111_2222u32 ^ 0x3333_4444u32)
        .wrapping_mul(8)
        .wrapping_add(7 * 28 - 8 * 13);
    if check("stack_frame", sf == exp_sf, sf, exp_sf) {
        pass += 1;
    } else {
        fail += 1;
    }

    // 7. RV32M mul/div/rem check.
    let mul_res = core::hint::black_box(1234u32).wrapping_mul(core::hint::black_box(567u32));
    if check("rv32m_mul", mul_res == 699_678, mul_res, 699_678) {
        pass += 1;
    } else {
        fail += 1;
    }
    let div_res = core::hint::black_box(699_678u32) / core::hint::black_box(567u32);
    if check("rv32m_div", div_res == 1234, div_res, 1234) {
        pass += 1;
    } else {
        fail += 1;
    }

    mailbox_write(3, fib10);
    mailbox_write(4, r8_check);
    report_summary(pass, fail);
    halt_wfi();
}
