#![no_std]
#![no_main]

use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use cortex_m::asm;
use cortex_m_rt::{entry, exception};
use panic_halt as _;
use stm32f4xx_hal::pac::{self, interrupt};
use stm32f4xx_hal::prelude::*;
use stm32f4xx_hal::rcc::Config;
use stm32f4xx_hal::serial::{Config as SerialConfig, Serial};

const MAILBOX_ADDR: *mut u32 = 0x2001_FF00 as *mut u32;
const TASK_STACK_WORDS: usize = 256;

#[repr(C, align(8))]
struct AlignedStack([u32; TASK_STACK_WORDS]);

static mut STACK_A: AlignedStack = AlignedStack([0; TASK_STACK_WORDS]);
static mut STACK_B: AlignedStack = AlignedStack([0; TASK_STACK_WORDS]);

#[unsafe(no_mangle)]
static mut CURRENT_TASK: u32 = 0;
#[unsafe(no_mangle)]
static mut TASK_PSP: [u32; 2] = [0; 2];
#[unsafe(no_mangle)]
static mut TASK_EXC_RETURN: [u32; 2] = [0xFFFF_FFFD; 2];
#[unsafe(no_mangle)]
static mut SWITCH_COUNT: u32 = 0;
#[unsafe(no_mangle)]
static mut SAW_FPU_EXC_RETURN: u32 = 0;

static TASK_A_ITERS: AtomicU32 = AtomicU32::new(0);
static TASK_B_ITERS: AtomicU32 = AtomicU32::new(0);
static FPU_ERR: AtomicU32 = AtomicU32::new(0);
static SCHED_DONE: AtomicBool = AtomicBool::new(false);
static SYSTICK_CNT: AtomicU32 = AtomicU32::new(0);
static TIM2_BASEPRI_CNT: AtomicU32 = AtomicU32::new(0);
static BASEPRI_OK: AtomicBool = AtomicBool::new(false);

fn write_mailbox(magic: u32, fail: u32, word2: u32, word3: u32) {
    unsafe {
        core::ptr::write_volatile(MAILBOX_ADDR.add(0), magic);
        core::ptr::write_volatile(MAILBOX_ADDR.add(1), fail);
        core::ptr::write_volatile(MAILBOX_ADDR.add(2), word2);
        core::ptr::write_volatile(MAILBOX_ADDR.add(3), word3);
    }
}

#[exception]
unsafe fn HardFault(_ef: &cortex_m_rt::ExceptionFrame) -> ! {
    write_mailbox(0xDEAD_FA01, 0xDEAD_FA01, unsafe { SWITCH_COUNT }, FPU_ERR.load(Ordering::Relaxed));
    loop {
        asm::wfi();
    }
}

#[interrupt]
fn TIM2() {
    let tim2 = unsafe { &*pac::TIM2::ptr() };
    tim2.sr().modify(|_, w| w.uif().clear());
    TIM2_BASEPRI_CNT.fetch_add(1, Ordering::Relaxed);
}

#[exception]
fn SysTick() {
    let ticks = SYSTICK_CNT.fetch_add(1, Ordering::Relaxed) + 1;
    if !SCHED_DONE.load(Ordering::Relaxed) {
        // Trigger PendSV every tick
        // ARMv7-M ARM §B3.2.4 ICSR (0xE000_ED04), bit 28 PENDSVSET
        unsafe {
            let icsr = 0xE000_ED04 as *mut u32;
            core::ptr::write_volatile(icsr, 1 << 28); // PENDSVSET
        }
        let sw = unsafe { SWITCH_COUNT };
        if ticks >= 25 || (sw >= 12 && TASK_A_ITERS.load(Ordering::Relaxed) >= 5 && TASK_B_ITERS.load(Ordering::Relaxed) >= 5) {
            SCHED_DONE.store(true, Ordering::Relaxed);
        }
    } else if unsafe { CURRENT_TASK } != 0 {
        // Ensure we switch back to Task A so it can run finish_from_task_a()
        // ARMv7-M ARM §B3.2.4 ICSR (0xE000_ED04), bit 28 PENDSVSET
        unsafe {
            let icsr = 0xE000_ED04 as *mut u32;
            core::ptr::write_volatile(icsr, 1 << 28); // PENDSVSET
        }
    }
}

// Pure assembly SVC (starts Task A using PSP and Thread mode unprivileged/privileged) and
// PendSV (saves/restores R4-R11 + conditional S16-S31 based on EXC_RETURN bit 4 == 0).
core::arch::global_asm!(
    ".syntax unified",
    ".thumb",
    ".global SVCall",
    ".type SVCall, %function",
    "SVCall:",
    "  ldr r0, =TASK_PSP",
    "  ldr r1, [r0, #0]",        // r1 = TASK_PSP[0]
    "  ldmia r1!, {{r4-r11}}",    // pop R4-R11 (Task A initial frame has no FP regs yet)
    "  msr psp, r1",
    "  mov r0, #0",
    "  msr basepri, r0",
    "  ldr lr, =0xFFFFFFFD",      // Return to Thread mode, PSP, basic frame
    "  bx lr",

    ".global PendSV",
    ".type PendSV, %function",
    "PendSV:",
    "  mrs r0, psp",
    "  isb",
    // If EXC_RETURN bit 4 == 0, caller used FPU: save S16-S31 and record flag
    "  tst lr, #0x10",
    "  it eq",
    "  vstmdbeq r0!, {{s16-s31}}",
    "  bne 1f",
    "  ldr r2, =SAW_FPU_EXC_RETURN",
    "  mov r3, #1",
    "  str r3, [r2]",
    "1:",
    "  stmdb r0!, {{r4-r11}}",
    // Save current PSP and EXC_RETURN
    "  ldr r1, =CURRENT_TASK",
    "  ldr r2, [r1]",
    "  ldr r3, =TASK_PSP",
    "  str r0, [r3, r2, lsl #2]",
    "  ldr r3, =TASK_EXC_RETURN",
    "  str lr, [r3, r2, lsl #2]",
    // Toggle CURRENT_TASK ^= 1 and increment SWITCH_COUNT
    "  eor r2, r2, #1",
    "  str r2, [r1]",
    "  ldr r3, =SWITCH_COUNT",
    "  ldr r12, [r3]",
    "  add r12, r12, #1",
    "  str r12, [r3]",
    // Load next task PSP and EXC_RETURN
    "  ldr r3, =TASK_PSP",
    "  ldr r0, [r3, r2, lsl #2]",
    "  ldr r3, =TASK_EXC_RETURN",
    "  ldr lr, [r3, r2, lsl #2]",
    "  ldmia r0!, {{r4-r11}}",
    "  tst lr, #0x10",
    "  it eq",
    "  vldmiaeq r0!, {{s16-s31}}",
    "  msr psp, r0",
    "  isb",
    "  bx lr",
);

extern "C" fn task_a() -> ! {
    // Task A uses both caller-saved (s0-s3) and callee-saved (s16-s19) FPU registers
    // with distinct values from Task B.
    let init_a: f32 = 1.25;
    let mul_a: f32 = 2.0;
    let add_a: f32 = 0.5;
    unsafe {
        core::arch::asm!(
            "vmov s16, {init_a}",
            "vmov s17, {mul_a}",
            "vmov s18, {add_a}",
            init_a = in(reg) init_a.to_bits(),
            mul_a = in(reg) mul_a.to_bits(),
            add_a = in(reg) add_a.to_bits(),
            out("s16") _,
            out("s17") _,
            out("s18") _,
        );
    }
    loop {
        if SCHED_DONE.load(Ordering::Relaxed) {
            finish_from_task_a();
        }
        let mut ok: u32;
        unsafe {
            // Compute s0 = s16 * s17 + s18 = 1.25 * 2.0 + 0.5 = 3.0
            // Burn a bit of time across ticks so PendSV fires mid-computation!
            core::arch::asm!(
                "vmul.f32 s0, s16, s17",
                "mov r12, #2500",
                "2:",
                "subs r12, r12, #1",
                "bne 2b",
                "vadd.f32 s1, s0, s18",
                "vmov {out_bits}, s1",
                out_bits = out(reg) ok,
                out("r12") _,
                out("s0") _,
                out("s1") _,
            );
        }
        let val = f32::from_bits(ok);
        if (val - 3.0_f32).abs() > 1e-5 {
            FPU_ERR.fetch_or(1, Ordering::Relaxed);
        }
        let s16_bits: u32;
        unsafe {
            core::arch::asm!("vmov {b}, s16", b = out(reg) s16_bits);
        }
        if (f32::from_bits(s16_bits) - 1.25_f32).abs() > 1e-5 {
            FPU_ERR.fetch_or(2, Ordering::Relaxed);
        }
        TASK_A_ITERS.fetch_add(1, Ordering::Relaxed);
        asm::wfi();
    }
}

extern "C" fn task_b() -> ! {
    // Task B uses completely different float constants in the exact same registers!
    let init_b: f32 = 10.5;
    let mul_b: f32 = 3.0;
    let add_b: f32 = 7.25;
    unsafe {
        core::arch::asm!(
            "vmov s16, {init_b}",
            "vmov s17, {mul_b}",
            "vmov s18, {add_b}",
            init_b = in(reg) init_b.to_bits(),
            mul_b = in(reg) mul_b.to_bits(),
            add_b = in(reg) add_b.to_bits(),
            out("s16") _,
            out("s17") _,
            out("s18") _,
        );
    }
    loop {
        if SCHED_DONE.load(Ordering::Relaxed) {
            asm::wfi();
            continue;
        }
        let mut ok: u32;
        unsafe {
            // Compute s0 = 10.5 * 3.0 + 7.25 = 38.75
            core::arch::asm!(
                "vmul.f32 s0, s16, s17",
                "mov r12, #2500",
                "3:",
                "subs r12, r12, #1",
                "bne 3b",
                "vadd.f32 s1, s0, s18",
                "vmov {out_bits}, s1",
                out_bits = out(reg) ok,
                out("r12") _,
                out("s0") _,
                out("s1") _,
            );
        }
        let val = f32::from_bits(ok);
        if (val - 38.75_f32).abs() > 1e-5 {
            FPU_ERR.fetch_or(4, Ordering::Relaxed);
        }
        let s16_bits: u32;
        unsafe {
            core::arch::asm!("vmov {b}, s16", b = out(reg) s16_bits);
        }
        if (f32::from_bits(s16_bits) - 10.5_f32).abs() > 1e-5 {
            FPU_ERR.fetch_or(8, Ordering::Relaxed);
        }
        TASK_B_ITERS.fetch_add(1, Ordering::Relaxed);
        asm::wfi();
    }
}

fn finish_from_task_a() -> ! {
    // Stop SysTick interrupt (clear TICKINT bit 1) so PendSV cannot preempt UART reporting
    // ARMv7-M ARM §B3.3.3 SYST_CSR (0xE000_E010)
    unsafe {
        let syst_csr = 0xE000_E010 as *mut u32;
        core::ptr::write_volatile(syst_csr, core::ptr::read_volatile(syst_csr) & !(1 << 1));
    }
    let sw = unsafe { SWITCH_COUNT };
    let saw_fpu = unsafe { SAW_FPU_EXC_RETURN };
    let a = TASK_A_ITERS.load(Ordering::Relaxed);
    let b = TASK_B_ITERS.load(Ordering::Relaxed);
    let fpu_err = FPU_ERR.load(Ordering::Relaxed);
    let bp_ok = BASEPRI_OK.load(Ordering::Relaxed);

    let mut fail = 0u32;
    if sw < 10 {
        fail |= 1 << 0;
    }
    if a < 3 || b < 3 {
        fail |= 1 << 1;
    }
    if fpu_err != 0 {
        fail |= 1 << 2;
    }
    if saw_fpu == 0 {
        fail |= 1 << 3;
    }
    if !bp_ok {
        fail |= 1 << 4;
    }

    let magic = if fail == 0 {
        0xCAFE_F402
    } else {
        0xDEAD_0000 | (fail & 0xFFFF)
    };
    write_mailbox(magic, fail, sw, (a << 16) | (b & 0xFFFF));

    struct Usart1Writer;
    impl Write for Usart1Writer {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let u = unsafe { &*pac::USART1::ptr() };
            for &byte in s.as_bytes() {
                while u.sr().read().txe().bit_is_clear() {
                    asm::nop();
                }
                u.dr().write(|w| unsafe { w.dr().bits(u16::from(byte)) });
            }
            Ok(())
        }
    }
    let mut w = Usart1Writer;
    let _ = write!(
        w,
        "HAL_F4_RTOS:SW={sw}:A={a}:B={b}:FPU_ERR={fpu_err}:EXC_FPU={saw_fpu}:BASEPRI={}",
        if bp_ok { "OK" } else { "ERR" }
    );
    if fail == 0 {
        let _ = w.write_str(":PASS\n");
    } else {
        let _ = write!(w, ":FAIL={fail:#x}\n");
    }
    let u = unsafe { &*pac::USART1::ptr() };
    for _ in 0..200_000u32 {
        if u.sr().read().tc().bit_is_set() {
            break;
        }
        asm::nop();
    }

    loop {
        write_mailbox(magic, fail, sw, (a << 16) | (b & 0xFFFF));
        asm::wfi();
    }
}

unsafe fn init_task_stack(stack: &mut AlignedStack, entry: extern "C" fn() -> !) -> u32 {
    let top = (stack.0.as_mut_ptr() as usize + TASK_STACK_WORDS * 4) & !7;
    let mut sp = top as *mut u32;
    // Basic hardware exception frame (8 words): R0, R1, R2, R3, R12, LR, PC, xPSR
    unsafe {
        sp = sp.sub(1);
        core::ptr::write_volatile(sp, 0x0100_0000); // xPSR (Thumb bit)
        sp = sp.sub(1);
        core::ptr::write_volatile(sp, entry as usize as u32); // PC
        sp = sp.sub(1);
        core::ptr::write_volatile(sp, 0xFFFF_FFFD); // LR
        sp = sp.sub(1);
        core::ptr::write_volatile(sp, 0x1212_1212); // R12
        sp = sp.sub(1);
        core::ptr::write_volatile(sp, 0x0303_0303); // R3
        sp = sp.sub(1);
        core::ptr::write_volatile(sp, 0x0202_0202); // R2
        sp = sp.sub(1);
        core::ptr::write_volatile(sp, 0x0101_0101); // R1
        sp = sp.sub(1);
        core::ptr::write_volatile(sp, 0x0000_0000); // R0
        // Software-saved R4-R11 (8 words)
        for i in 0..8 {
            sp = sp.sub(1);
            core::ptr::write_volatile(sp, 0x0400_0000 + i);
        }
    }
    sp as u32
}

#[entry]
fn main() -> ! {
    let dp = pac::Peripherals::take().unwrap();
    let mut cp = cortex_m::Peripherals::take().unwrap();

    let mut rcc = dp.RCC.freeze(
        Config::hse(8.MHz())
            .sysclk(168.MHz())
            .pclk1(42.MHz())
            .pclk2(84.MHz()),
    );

    let gpioa = dp.GPIOA.split(&mut rcc);
    let tx_pin = gpioa.pa9.into_alternate();
    let rx_pin = gpioa.pa10.into_alternate();
    let _serial: Serial<_, u8> = Serial::new(
        dp.USART1,
        (tx_pin, rx_pin),
        SerialConfig::default().baudrate(115_200.bps()),
        &mut rcc,
    )
    .unwrap();

    // Ensure FPU CP10/CP11 enabled + FPCCR.ASPEN|LSPEN enabled
    unsafe {
        let cpacr = 0xE000_ED88 as *mut u32;
        core::ptr::write_volatile(cpacr, core::ptr::read_volatile(cpacr) | (0xF << 20));
        let fpccr = 0xE000_EF34 as *mut u32;
        core::ptr::write_volatile(fpccr, core::ptr::read_volatile(fpccr) | (3 << 30));
        asm::dsb();
        asm::isb();
    }

    // Test BASEPRI critical section using TIM2 IRQ at priority 0xA0 masked by BASEPRI=0x80
    let rcc_raw = unsafe { &*pac::RCC::ptr() };
    rcc_raw.apb1enr().modify(|_, w| w.tim2en().set_bit());
    let tim2 = unsafe { &*pac::TIM2::ptr() };
    tim2.psc().write(|w| unsafe { w.psc().bits(41) });
    tim2.arr().write(|w| unsafe { w.arr().bits(100) });
    tim2.dier().write(|w| w.uie().set_bit());
    unsafe {
        cp.NVIC.set_priority(pac::Interrupt::TIM2, 0xA0);
        pac::NVIC::unmask(pac::Interrupt::TIM2);
        // Raise BASEPRI to 0x80 (masks priority >= 0x80, including TIM2 at 0xA0)
        core::arch::asm!("mov r0, #0x80", "msr basepri, r0", "isb", out("r0") _);
        // Trigger TIM2 update event manually via EGR.UG
        tim2.egr().write(|w| w.ug().set_bit());
        for _ in 0..200u32 {
            asm::nop();
        }
        let during_mask = TIM2_BASEPRI_CNT.load(Ordering::Relaxed);
        // Clear BASEPRI -> TIM2 IRQ must fire immediately!
        core::arch::asm!("mov r0, #0", "msr basepri, r0", "isb", out("r0") _);
        for _ in 0..200u32 {
            asm::nop();
        }
        let after_unmask = TIM2_BASEPRI_CNT.load(Ordering::Relaxed);
        BASEPRI_OK.store(during_mask == 0 && after_unmask >= 1, Ordering::Relaxed);
        tim2.cr1().write(|w| w.cen().clear_bit());
        tim2.dier().write(|w| w.uie().clear_bit());
        pac::NVIC::mask(pac::Interrupt::TIM2);
    }

    // Initialize Task A & B stacks
    unsafe {
        TASK_PSP[0] = init_task_stack(&mut *core::ptr::addr_of_mut!(STACK_A), task_a);
        TASK_PSP[1] = init_task_stack(&mut *core::ptr::addr_of_mut!(STACK_B), task_b);
        CURRENT_TASK = 0;
        TASK_EXC_RETURN = [0xFFFF_FFFD, 0xFFFF_FFFD];
        SWITCH_COUNT = 0;
        SAW_FPU_EXC_RETURN = 0;

        // Priorities: SVCall=0x00, SysTick=0xE0, PendSV=0xF0
        cp.SCB.set_priority(cortex_m::peripheral::scb::SystemHandler::SVCall, 0x00);
        cp.SCB.set_priority(cortex_m::peripheral::scb::SystemHandler::SysTick, 0xE0);
        cp.SCB.set_priority(cortex_m::peripheral::scb::SystemHandler::PendSV, 0xF0);
    }

    // Configure SysTick 1 kHz (168 MHz)
    cp.SYST.set_clock_source(cortex_m::peripheral::syst::SystClkSource::Core);
    cp.SYST.set_reload(168_000 - 1);
    cp.SYST.clear_current();
    cp.SYST.enable_interrupt();
    cp.SYST.enable_counter();

    // Launch Task A via SVC!
    unsafe {
        core::arch::asm!("svc #0");
    }

    loop {
        asm::wfi();
    }
}
