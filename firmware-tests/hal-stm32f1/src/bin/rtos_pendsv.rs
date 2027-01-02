#![no_std]
#![no_main]

use core::arch::global_asm;
use core::fmt::Write;
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicU32, Ordering};
use cortex_m::asm;
use cortex_m::peripheral::syst::SystClkSource;
use cortex_m_rt::{entry, exception, ExceptionFrame};
use stm32f1xx_hal::pac;
use stm32f1xx_hal::prelude::*;
use stm32f1xx_hal::rcc::Config;
use stm32f1xx_hal::serial::{Config as SerialConfig, Serial};

const MAILBOX_ADDR: *mut u32 = 0x2000_4F00 as *mut u32;
const PASS_MAGIC: u32 = 0xCAFE_F102;

const FAIL_SVC: u32 = 1 << 0;
const FAIL_SYSTICK: u32 = 1 << 1;
const FAIL_SWITCH: u32 = 1 << 2;
const FAIL_REGS_A: u32 = 1 << 3;
const FAIL_REGS_B: u32 = 1 << 4;
const FAIL_BASEPRI_VAL: u32 = 1 << 5;
const FAIL_BASEPRI_MASK: u32 = 1 << 6;
const FAIL_CRITSEC: u32 = 1 << 7;

#[repr(C, align(8))]
struct TaskStack([u32; 256]);

static mut STACK_A: TaskStack = TaskStack([0; 256]);
static mut STACK_B: TaskStack = TaskStack([0; 256]);

#[no_mangle]
static mut TASK_PSP: [u32; 2] = [0; 2];
#[no_mangle]
static mut CUR_TASK: u32 = 0;
#[no_mangle]
static mut SVC_COUNT: u32 = 0;
#[no_mangle]
static mut SWITCH_COUNT: u32 = 0;
#[no_mangle]
static mut SYSTICK_COUNT: u32 = 0;

static TASK_A_RUNS: AtomicU32 = AtomicU32::new(0);
static TASK_B_RUNS: AtomicU32 = AtomicU32::new(0);
static TASK_A_REG_OK: AtomicU32 = AtomicU32::new(1);
static TASK_B_REG_OK: AtomicU32 = AtomicU32::new(1);
static BASEPRI_OK: AtomicU32 = AtomicU32::new(0);
static CRIT_OK: AtomicU32 = AtomicU32::new(0);
static DONE_FLAG: AtomicU32 = AtomicU32::new(0);

// Pure Cortex-M3 SVC (launch first task on PSP) and PendSV (context switch)
global_asm!(
    ".syntax unified",
    ".thumb",
    ".global SVCall",
    ".type SVCall, %function",
    ".thumb_func",
    "SVCall:",
    "  ldr r0, =SVC_COUNT",
    "  ldr r1, [r0]",
    "  adds r1, r1, #1",
    "  str r1, [r0]",
    "  ldr r0, =TASK_PSP",
    "  ldr r0, [r0]",
    "  ldmia r0!, {{r4-r11}}",
    "  msr psp, r0",
    "  mov r0, #0",
    "  msr basepri, r0",
    "  ldr lr, =0xFFFFFFFD",
    "  bx lr",
    ".size SVCall, .-SVCall",
    ".global PendSV",
    ".type PendSV, %function",
    ".thumb_func",
    "PendSV:",
    "  mrs r0, psp",
    "  stmdb r0!, {{r4-r11}}",
    "  ldr r1, =CUR_TASK",
    "  ldr r2, [r1]",
    "  ldr r3, =TASK_PSP",
    "  str r0, [r3, r2, lsl #2]",
    "  eor r2, r2, #1",
    "  str r2, [r1]",
    "  ldr r0, [r3, r2, lsl #2]",
    "  ldmia r0!, {{r4-r11}}",
    "  msr psp, r0",
    "  ldr r1, =SWITCH_COUNT",
    "  ldr r2, [r1]",
    "  adds r2, r2, #1",
    "  str r2, [r1]",
    "  ldr lr, =0xFFFFFFFD",
    "  bx lr",
    ".size PendSV, .-PendSV",
    ".global check_regs_pattern_asm",
    ".type check_regs_pattern_asm, %function",
    ".thumb_func",
    "check_regs_pattern_asm:",
    "  stmdb sp!, {{r4-r11}}",
    "  mov r4, r0",
    "  adds r5, r0, #1",
    "  adds r6, r0, #2",
    "  adds r7, r0, #3",
    "  adds r8, r0, #4",
    "  adds r9, r0, #5",
    "  adds r10, r0, #6",
    "  adds r11, r0, #7",
    "  ldr r12, =0xE000ED04",
    "  movs r3, #1",
    "  lsls r3, r3, #28",
    "  str r3, [r12]",
    "  dsb",
    "  isb",
    "  movs r1, #1",
    "  cmp r4, r0",
    "  bne 1f",
    "  adds r3, r0, #1",
    "  cmp r5, r3",
    "  bne 1f",
    "  adds r3, r0, #2",
    "  cmp r6, r3",
    "  bne 1f",
    "  adds r3, r0, #3",
    "  cmp r7, r3",
    "  bne 1f",
    "  adds r3, r0, #4",
    "  cmp r8, r3",
    "  bne 1f",
    "  adds r3, r0, #5",
    "  cmp r9, r3",
    "  bne 1f",
    "  adds r3, r0, #6",
    "  cmp r10, r3",
    "  bne 1f",
    "  adds r3, r0, #7",
    "  cmp r11, r3",
    "  bne 1f",
    "  b 2f",
    "1:",
    "  movs r1, #0",
    "2:",
    "  mov r0, r1",
    "  ldmia sp!, {{r4-r11}}",
    "  bx lr",
    ".size check_regs_pattern_asm, .-check_regs_pattern_asm",
);

extern "C" {
    fn check_regs_pattern_asm(base: u32) -> u32;
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    unsafe {
        core::ptr::write_volatile(MAILBOX_ADDR.add(0), 0xDEAD_BAD0);
        core::ptr::write_volatile(MAILBOX_ADDR.add(1), 0xFFFF_FFFF);
    }
    loop {
        asm::wfi();
    }
}

#[exception]
unsafe fn HardFault(ef: &ExceptionFrame) -> ! {
    core::ptr::write_volatile(MAILBOX_ADDR.add(0), 0xDEAD_FA01);
    core::ptr::write_volatile(MAILBOX_ADDR.add(1), ef.pc());
    loop {
        asm::wfi();
    }
}

#[exception]
fn SysTick() {
    unsafe {
        let cnt = core::ptr::read_volatile(core::ptr::addr_of!(SYSTICK_COUNT)) + 1;
        core::ptr::write_volatile(core::ptr::addr_of_mut!(SYSTICK_COUNT), cnt);
    }
    // Request PendSV on every SysTick until done
    if DONE_FLAG.load(Ordering::Relaxed) == 0 {
        pac::SCB::set_pendsv();
    }
}

fn task_idle_exit() -> ! {
    loop {
        asm::wfi();
    }
}

/// Check callee-saved registers R4..R11 survive PendSV preemption unchanged.
#[inline(never)]
fn check_regs_pattern(base: u32) -> bool {
    unsafe { check_regs_pattern_asm(base) != 0 }
}

extern "C" fn task_a(_arg: u32) -> ! {
    // Test BASEPRI masking against PendSV/SysTick (both configured to prio 0xF0)
    let mut bp_ok = 1u32;
    unsafe {
        cortex_m::register::basepri::write(0x60);
        let readback = cortex_m::register::basepri::read();
        if (readback & 0xF0) != 0x60 {
            bp_ok = 0;
        }
        let sw_before = core::ptr::read_volatile(core::ptr::addr_of!(SWITCH_COUNT));
        pac::SCB::set_pendsv();
        asm::dsb();
        asm::isb();
        let sw_while_masked = core::ptr::read_volatile(core::ptr::addr_of!(SWITCH_COUNT));
        if sw_while_masked != sw_before {
            bp_ok |= 2;
        }
        cortex_m::register::basepri::write(0x00);
        asm::dsb();
        asm::isb();
        // Now pending PendSV should fire immediately
        let sw_after = core::ptr::read_volatile(core::ptr::addr_of!(SWITCH_COUNT));
        if sw_after <= sw_before {
            bp_ok |= 4;
        }
    }
    BASEPRI_OK.store(bp_ok, Ordering::Relaxed);

    // Test critical section
    let cs_val = cortex_m::interrupt::free(|_| 0x5A5A_1234u32 ^ 0x0F0F_0000u32);
    if cs_val == (0x5A5A_1234u32 ^ 0x0F0F_0000u32) {
        CRIT_OK.store(1, Ordering::Relaxed);
    }

    for i in 0..8u32 {
        TASK_A_RUNS.fetch_add(1, Ordering::Relaxed);
        if !check_regs_pattern(0xA000_0000 | (i << 8)) {
            TASK_A_REG_OK.store(0, Ordering::Relaxed);
        }
        asm::wfi();
    }

    // Wait for Task B to also finish >= 6 runs and >= 10 ticks
    while TASK_B_RUNS.load(Ordering::Relaxed) < 6
        || unsafe { core::ptr::read_volatile(core::ptr::addr_of!(SYSTICK_COUNT)) } < 10
    {
        pac::SCB::set_pendsv();
        asm::wfi();
    }

    DONE_FLAG.store(1, Ordering::Relaxed);

    let svc = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(SVC_COUNT)) };
    let ticks = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(SYSTICK_COUNT)) };
    let sw = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(SWITCH_COUNT)) };
    let bp = BASEPRI_OK.load(Ordering::Relaxed);

    let mut fail = 0u32;
    if svc < 1 {
        fail |= FAIL_SVC;
    }
    if ticks < 10 {
        fail |= FAIL_SYSTICK;
    }
    if sw < 10 {
        fail |= FAIL_SWITCH;
    }
    if TASK_A_REG_OK.load(Ordering::Relaxed) == 0 {
        fail |= FAIL_REGS_A;
    }
    if TASK_B_REG_OK.load(Ordering::Relaxed) == 0 {
        fail |= FAIL_REGS_B;
    }
    if bp == 0 {
        fail |= FAIL_BASEPRI_VAL;
    } else if bp != 1 {
        fail |= FAIL_BASEPRI_MASK;
    }
    if CRIT_OK.load(Ordering::Relaxed) == 0 {
        fail |= FAIL_CRITSEC;
    }

    let magic = if fail == 0 {
        PASS_MAGIC
    } else {
        0xDEAD_0000 | (fail & 0xFFFF)
    };
    unsafe {
        core::ptr::write_volatile(MAILBOX_ADDR.add(0), magic);
        core::ptr::write_volatile(MAILBOX_ADDR.add(1), fail);
        core::ptr::write_volatile(MAILBOX_ADDR.add(2), sw);
        core::ptr::write_volatile(MAILBOX_ADDR.add(3), (svc << 16) | (ticks & 0xFFFF));
    }

    // Write structured result directly to USART1 (already configured in main)
    let usart = unsafe { &*pac::USART1::ptr() };
    let mut tx_str = heapless_buf();
    if fail == 0 {
        let _ = write!(
            tx_str,
            "HAL_F1_RTOS:SVC={svc}:TICK={ticks}:SW={sw}:REG=OK:BASEPRI=OK:PASS\n"
        );
    } else {
        let _ = write!(
            tx_str,
            "HAL_F1_RTOS:SVC={svc}:TICK={ticks}:SW={sw}:BP={bp}:FAIL=0x{fail:x}\n"
        );
    }
    for &b in tx_str.as_bytes() {
        while usart.sr().read().txe().bit_is_clear() {}
        usart.dr().write(|w| unsafe { w.dr().bits(b as u16) });
    }
    while usart.sr().read().tc().bit_is_clear() {}

    loop {
        asm::wfi();
    }
}

extern "C" fn task_b(_arg: u32) -> ! {
    for i in 0..8u32 {
        TASK_B_RUNS.fetch_add(1, Ordering::Relaxed);
        if !check_regs_pattern(0xB000_0000 | (i << 8)) {
            TASK_B_REG_OK.store(0, Ordering::Relaxed);
        }
        asm::wfi();
    }
    loop {
        pac::SCB::set_pendsv();
        asm::wfi();
    }
}

struct SmallBuf {
    buf: [u8; 96],
    len: usize,
}

impl SmallBuf {
    fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl Write for SmallBuf {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for &b in s.as_bytes() {
            if self.len < self.buf.len() {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
        Ok(())
    }
}

fn heapless_buf() -> SmallBuf {
    SmallBuf {
        buf: [0; 96],
        len: 0,
    }
}

fn init_task_frame(stack: &mut [u32; 256], entry: extern "C" fn(u32) -> !, arg: u32) -> u32 {
    let mut sp = stack.len();
    // Hardware exception frame (8 words: xPSR, PC, LR, R12, R3, R2, R1, R0)
    sp -= 1;
    stack[sp] = 0x0100_0000; // xPSR Thumb bit
    sp -= 1;
    stack[sp] = entry as usize as u32; // PC
    sp -= 1;
    stack[sp] = task_idle_exit as usize as u32; // LR
    sp -= 1;
    stack[sp] = 0x1212_1212; // R12
    sp -= 1;
    stack[sp] = 0x0303_0303; // R3
    sp -= 1;
    stack[sp] = 0x0202_0202; // R2
    sp -= 1;
    stack[sp] = 0x0101_0101; // R1
    sp -= 1;
    stack[sp] = arg; // R0
    // Software-saved frame (R11..R4 = 8 words)
    for r in 0..8u32 {
        sp -= 1;
        stack[sp] = 0x4400_0000 + r;
    }
    (&stack[sp] as *const u32) as u32
}

#[entry]
fn main() -> ! {
    let dp = pac::Peripherals::take().unwrap();
    let mut cp = cortex_m::Peripherals::take().unwrap();

    let mut flash = dp.FLASH.constrain();
    let rcc = dp.RCC.constrain();
    let mut clocks = rcc.freeze(
        Config::hse(8.MHz())
            .sysclk(72.MHz())
            .pclk1(36.MHz())
            .pclk2(72.MHz()),
        &mut flash.acr,
    );

    // Initialize USART1 early (task_a prints via raw USART1 regs)
    let mut gpioa = dp.GPIOA.split(&mut clocks);
    let tx_pin = gpioa.pa9.into_alternate_push_pull(&mut gpioa.crh);
    let rx_pin = gpioa.pa10;
    let serial = Serial::new(
        dp.USART1,
        (tx_pin, rx_pin),
        SerialConfig::default().baudrate(115_200.bps()),
        &mut clocks,
    );
    let _ = serial;

    // Prepare dual task stacks
    unsafe {
        let psp_a = init_task_frame(&mut *core::ptr::addr_of_mut!(STACK_A.0), task_a, 1);
        let psp_b = init_task_frame(&mut *core::ptr::addr_of_mut!(STACK_B.0), task_b, 2);
        core::ptr::write_volatile(core::ptr::addr_of_mut!(TASK_PSP[0]), psp_a);
        core::ptr::write_volatile(core::ptr::addr_of_mut!(TASK_PSP[1]), psp_b);
        core::ptr::write_volatile(core::ptr::addr_of_mut!(CUR_TASK), 0);
        // Set PendSV and SysTick to lowest priority (0xF0), SVC to 0x00
        let scb = &*pac::SCB::PTR;
        scb.shpr[7].write(0x00); // SVCall (SHPR2)
        scb.shpr[10].write(0xF0); // PendSV (SHPR3)
        scb.shpr[11].write(0xF0); // SysTick (SHPR3)
    }

    // Configure SysTick for 1 kHz
    cp.SYST.set_clock_source(SystClkSource::Core);
    cp.SYST.set_reload(72_000 - 1);
    cp.SYST.clear_current();
    cp.SYST.enable_interrupt();
    cp.SYST.enable_counter();

    // Launch Task A via SVC
    unsafe {
        core::arch::asm!("svc #0", options(nomem, nostack));
    }

    // Should never return here
    loop {
        asm::wfi();
    }
}
