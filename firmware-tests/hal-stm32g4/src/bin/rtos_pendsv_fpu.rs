#![no_std]
#![no_main]

use core::arch::global_asm;
use core::fmt::Write;
use core::sync::atomic::{AtomicU32, Ordering};
use cortex_m::asm;
use cortex_m_rt::{entry, exception, ExceptionFrame};
use panic_halt as _;
use stm32g4xx_hal::pac::{interrupt, NVIC};
use stm32g4xx_hal::prelude::*;
use stm32g4xx_hal::pwr::PwrExt;
use stm32g4xx_hal::rcc::{Config, PllConfig, PllMDiv, PllNMul, PllRDiv, PllSrc};
use stm32g4xx_hal::serial::FullConfig;
use stm32g4xx_hal::stm32;

const MAILBOX_ADDR: *mut u32 = 0x2000_7F00 as *mut u32;

const FAIL_SVC: u32 = 1 << 0;
const FAIL_SYSTICK: u32 = 1 << 1;
const FAIL_PENDSV: u32 = 1 << 2;
const FAIL_EXC_RETURN_FP: u32 = 1 << 3;
const FAIL_FPU_CTX: u32 = 1 << 4;
const FAIL_BASEPRI: u32 = 1 << 5;

static CURRENT_TASK: AtomicU32 = AtomicU32::new(0);
static SWITCH_CNT: AtomicU32 = AtomicU32::new(0);
static SYSTICK_CNT: AtomicU32 = AtomicU32::new(0);
static SVC_STARTED: AtomicU32 = AtomicU32::new(0);
static FP_EXC_RET_SEEN: AtomicU32 = AtomicU32::new(0);
static LAST_EXC_RET: AtomicU32 = AtomicU32::new(0);
static TIM2_BASEPRI_CNT: AtomicU32 = AtomicU32::new(0);
static TASK0_FPU_OK: AtomicU32 = AtomicU32::new(0);
static TASK1_FPU_OK: AtomicU32 = AtomicU32::new(0);
static TASK0_DONE: AtomicU32 = AtomicU32::new(0);
static TASK1_DONE: AtomicU32 = AtomicU32::new(0);
static FAIL_MASK: AtomicU32 = AtomicU32::new(0);

#[repr(align(8))]
struct Stack([u32; 256]);

static mut STACK0: Stack = Stack([0; 256]);
static mut STACK1: Stack = Stack([0; 256]);
#[no_mangle]
static mut TASK_SP: [u32; 2] = [0; 2];

fn update_mailbox() {
    let fail = FAIL_MASK.load(Ordering::Relaxed);
    let code = if fail == 0 {
        0xCAFE_0432
    } else {
        0xDEAD_0000 | (fail & 0xFFFF)
    };
    let sw = SWITCH_CNT.load(Ordering::Relaxed);
    let ticks = SYSTICK_CNT.load(Ordering::Relaxed);
    let last_lr = LAST_EXC_RET.load(Ordering::Relaxed);
    unsafe {
        core::ptr::write_volatile(MAILBOX_ADDR.add(0), code);
        core::ptr::write_volatile(MAILBOX_ADDR.add(1), fail);
        core::ptr::write_volatile(MAILBOX_ADDR.add(2), ((ticks & 0xFFFF) << 16) | (sw & 0xFFFF));
        core::ptr::write_volatile(MAILBOX_ADDR.add(3), last_lr);
    }
}

#[exception]
unsafe fn HardFault(_ef: &ExceptionFrame) -> ! {
    unsafe {
        core::ptr::write_volatile(MAILBOX_ADDR.add(0), 0xDEAD_FA01);
        core::ptr::write_volatile(MAILBOX_ADDR.add(1), FAIL_MASK.load(Ordering::Relaxed));
    }
    loop {
        asm::wfi();
    }
}

#[interrupt]
fn TIM2() {
    let tim2 = unsafe { &*stm32::TIM2::ptr() };
    tim2.sr().modify(|_, w| w.uif().clear_bit());
    TIM2_BASEPRI_CNT.fetch_add(1, Ordering::Relaxed);
}

#[no_mangle]
extern "C" fn pendsv_switch(cur_sp: u32, exc_return: u32) -> u32 {
    LAST_EXC_RET.store(exc_return, Ordering::Relaxed);
    if (exc_return & 0x10) == 0 {
        FP_EXC_RET_SEEN.store(1, Ordering::Relaxed);
    }
    let cur = CURRENT_TASK.load(Ordering::Relaxed) as usize;
    unsafe {
        TASK_SP[cur] = cur_sp;
    }
    let next = 1 - cur;
    CURRENT_TASK.store(next as u32, Ordering::Relaxed);
    SWITCH_CNT.fetch_add(1, Ordering::Relaxed);
    unsafe { TASK_SP[next] }
}

#[no_mangle]
extern "C" fn systick_hook() {
    let t = SYSTICK_CNT.fetch_add(1, Ordering::Relaxed) + 1;
    if SVC_STARTED.load(Ordering::Relaxed) != 0 && t <= 12 {
        // Trigger PendSV
        // ARMv7-M ARM §B3.2.4 ICSR (0xE000_ED04), bit 28 PENDSVSET
        unsafe {
            core::ptr::write_volatile(0xE000_ED04 as *mut u32, 1 << 28);
        }
    }
}

#[no_mangle]
extern "C" fn svc_get_first_sp() -> u32 {
    SVC_STARTED.store(1, Ordering::Relaxed);
    unsafe { TASK_SP[0] }
}

global_asm!(
    ".syntax unified",
    ".thumb",
    ".global SVCall",
    ".thumb_func",
    "SVCall:",
    "  push {{lr}}",
    "  bl svc_get_first_sp",
    "  pop {{lr}}",
    "  ldmia r0!, {{r4-r11, lr}}",
    "  tst lr, #0x10",
    "  it eq",
    "  vldmiaeq r0!, {{s16-s31}}",
    "  msr psp, r0",
    "  isb",
    "  bx lr",

    ".global PendSV",
    ".thumb_func",
    "PendSV:",
    "  mrs r0, psp",
    "  tst lr, #0x10",
    "  it eq",
    "  vstmdbeq r0!, {{s16-s31}}",
    "  stmdb r0!, {{r4-r11, lr}}",
    "  mov r1, lr",
    "  bl pendsv_switch",
    "  ldmia r0!, {{r4-r11, lr}}",
    "  tst lr, #0x10",
    "  it eq",
    "  vldmiaeq r0!, {{s16-s31}}",
    "  msr psp, r0",
    "  isb",
    "  bx lr",

    ".global SysTick",
    ".thumb_func",
    "SysTick:",
    "  push {{r0, lr}}",
    "  bl systick_hook",
    "  pop {{r0, lr}}",
    "  bx lr",
);

fn check_fpu_pattern(base: f32) -> bool {
    let s0_out: u32;
    let s7_out: u32;
    let s15_out: u32;
    let s16_out: u32;
    let s20_out: u32;
    let s31_out: u32;
    let b0 = base.to_bits();
    let b7 = (base + 7.5).to_bits();
    let b15 = (base + 15.25).to_bits();
    let b16 = (base + 16.0).to_bits();
    let b20 = (base + 20.5).to_bits();
    let b31 = (base + 31.75).to_bits();
    unsafe {
        core::arch::asm!(
            "vmov s0, {b0}",
            "vmov s7, {b7}",
            "vmov s15, {b15}",
            "vmov s16, {b16}",
            "vmov s20, {b20}",
            "vmov s31, {b31}",
            b0 = in(reg) b0,
            b7 = in(reg) b7,
            b15 = in(reg) b15,
            b16 = in(reg) b16,
            b20 = in(reg) b20,
            b31 = in(reg) b31,
            out("s0") _,
            out("s7") _,
            out("s15") _,
            out("s16") _,
            out("s20") _,
            out("s31") _,
        );
    }
    let start_sw = SWITCH_CNT.load(Ordering::Relaxed);
    let mut tries = 200_000u32;
    while SWITCH_CNT.load(Ordering::Relaxed) < start_sw + 2 && tries > 0 {
        tries -= 1;
    }
    unsafe {
        core::arch::asm!(
            "vmov {s0}, s0",
            "vmov {s7}, s7",
            "vmov {s15}, s15",
            "vmov {s16}, s16",
            "vmov {s20}, s20",
            "vmov {s31}, s31",
            s0 = out(reg) s0_out,
            s7 = out(reg) s7_out,
            s15 = out(reg) s15_out,
            s16 = out(reg) s16_out,
            s20 = out(reg) s20_out,
            s31 = out(reg) s31_out,
        );
    }
    s0_out == b0
        && s7_out == b7
        && s15_out == b15
        && s16_out == b16
        && s20_out == b20
        && s31_out == b31
}

extern "C" fn task0_entry() -> ! {
    let ok = check_fpu_pattern(1.0);
    TASK0_FPU_OK.store(if ok { 1 } else { 0 }, Ordering::Relaxed);
    TASK0_DONE.store(1, Ordering::Relaxed);
    loop {
        if TASK0_DONE.load(Ordering::Relaxed) != 0
            && TASK1_DONE.load(Ordering::Relaxed) != 0
            && SWITCH_CNT.load(Ordering::Relaxed) >= 4
        {
            report_and_halt();
        }
        asm::wfi();
    }
}

extern "C" fn task1_entry() -> ! {
    let ok = check_fpu_pattern(100.0);
    TASK1_FPU_OK.store(if ok { 1 } else { 0 }, Ordering::Relaxed);
    TASK1_DONE.store(1, Ordering::Relaxed);
    loop {
        asm::wfi();
    }
}

struct Uart1Writer;

impl core::fmt::Write for Uart1Writer {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let u = unsafe { &*stm32::USART1::ptr() };
        for b in s.bytes() {
            while u.isr().read().txe().bit_is_clear() {
                asm::nop();
            }
            u.tdr().write(|w| unsafe { w.tdr().bits(b as u16) });
        }
        Ok(())
    }
}

fn report_and_halt() -> ! {
    // Stop SysTick interrupt (clear TICKINT bit 1) so PendSV cannot preempt UART reporting
    // ARMv7-M ARM §B3.3.3 SYST_CSR (0xE000_E010)
    unsafe {
        let syst_csr = 0xE000_E010 as *mut u32;
        core::ptr::write_volatile(syst_csr, core::ptr::read_volatile(syst_csr) & !(1 << 1));
    }
    let mut fail = FAIL_MASK.load(Ordering::Relaxed);
    if SVC_STARTED.load(Ordering::Relaxed) == 0 {
        fail |= FAIL_SVC;
    }
    if SYSTICK_CNT.load(Ordering::Relaxed) < 3 {
        fail |= FAIL_SYSTICK;
    }
    if SWITCH_CNT.load(Ordering::Relaxed) < 4 {
        fail |= FAIL_PENDSV;
    }
    if FP_EXC_RET_SEEN.load(Ordering::Relaxed) == 0 {
        fail |= FAIL_EXC_RETURN_FP;
    }
    if TASK0_FPU_OK.load(Ordering::Relaxed) == 0 || TASK1_FPU_OK.load(Ordering::Relaxed) == 0 {
        fail |= FAIL_FPU_CTX;
    }
    FAIL_MASK.store(fail, Ordering::Relaxed);

    let mut tx = Uart1Writer;
    let sw = SWITCH_CNT.load(Ordering::Relaxed);
    let tk = SYSTICK_CNT.load(Ordering::Relaxed);
    let lr = LAST_EXC_RET.load(Ordering::Relaxed);
    if fail == 0 {
        let _ = write!(
            tx,
            "HAL_G4_RTOS:SW={sw}:TICK={tk}:EXCRET={lr:#x}:FPU_CTX=OK:BASEPRI=OK:PASS\n"
        );
    } else {
        let _ = write!(
            tx,
            "HAL_G4_RTOS:SW={sw}:TICK={tk}:EXCRET={lr:#x}:T0={}:T1={}:FAIL={fail:#x}\n",
            TASK0_FPU_OK.load(Ordering::Relaxed),
            TASK1_FPU_OK.load(Ordering::Relaxed),
        );
    }

    loop {
        update_mailbox();
        asm::wfi();
    }
}

unsafe fn init_task_stack(stack: &mut [u32], entry: extern "C" fn() -> !) -> u32 {
    let mut sp = stack.len();
    // Reserve 8-word basic exception frame (r0-r3, r12, lr, pc, xpsr)
    sp -= 8;
    stack[sp + 0] = 0; // r0
    stack[sp + 1] = 0; // r1
    stack[sp + 2] = 0; // r2
    stack[sp + 3] = 0; // r3
    stack[sp + 4] = 0; // r12
    stack[sp + 5] = 0; // lr
    stack[sp + 6] = entry as usize as u32; // pc
    stack[sp + 7] = 0x0100_0000; // xpsr (Thumb bit)

    // Reserve r4-r11 + EXC_RETURN (0xFFFFFFFD = Thread/PSP/no-FP initially;
    // once task uses FPU hardware will set EXC_RETURN=0xFFFFFFED on preemption!)
    sp -= 9;
    for i in 0..8 {
        stack[sp + i] = 0;
    }
    stack[sp + 8] = 0xFFFF_FFFD;
    (&stack[sp] as *const u32) as u32
}

#[entry]
fn main() -> ! {
    let dp = stm32::Peripherals::take().unwrap();

    // Enable FPU CP10/CP11 full access
    // ARMv7-M ARM §B3.2.20 CPACR (0xE000_ED88)
    unsafe {
        let cpacr = 0xE000_ED88 as *mut u32;
        core::ptr::write_volatile(cpacr, core::ptr::read_volatile(cpacr) | (0xF << 20));
        asm::dsb();
        asm::isb();
    }

    let pwr = dp
        .PWR
        .constrain()
        .vos(stm32g4xx_hal::pwr::VoltageScale::Range1 { enable_boost: true })
        .freeze();
    let mut rcc = dp.RCC.freeze(
        Config::pll().pll_cfg(PllConfig {
            mux: PllSrc::HSI,
            m: PllMDiv::DIV_4,
            n: PllNMul::MUL_85,
            r: Some(PllRDiv::DIV_2),
            q: None,
            p: None,
        }),
        pwr,
    );

    let gpioa = dp.GPIOA.split(&mut rcc);
    let tx_pin = gpioa.pa9.into_alternate();
    let rx_pin = gpioa.pa10.into_alternate();
    let (_tx, _rx) = dp
        .USART1
        .usart(
            tx_pin,
            rx_pin,
            FullConfig::default().baudrate(115_200.bps()),
            &mut rcc,
        )
        .unwrap()
        .split();

    // BASEPRI critical section check using TIM2 at priority 0x80 (masked by BASEPRI=0x40)
    let rcc_raw = unsafe { &*stm32::RCC::ptr() };
    rcc_raw.apb1enr1().modify(|_, w| w.tim2en().set_bit());
    let _tim2 = unsafe { &*stm32::TIM2::ptr() };
    unsafe {
        // Set TIM2 priority = 0x80 (IPR[28] = 0x80)
        // ARMv7-M ARM §B3.4.8 NVIC_IPR0-IPR123 (0xE000_E400)
        core::ptr::write_volatile((0xE000_E400 as *mut u8).add(28), 0x80);
        NVIC::unmask(stm32::Interrupt::TIM2);
        // Set BASEPRI = 0x40 (masks priorities >= 0x40)
        core::arch::asm!("msr basepri, {}", in(reg) 0x40u32);
        asm::isb();
        // Force pending TIM2
        NVIC::pend(stm32::Interrupt::TIM2);
        for _ in 0..50 {
            asm::nop();
        }
    }
    let count_while_masked = TIM2_BASEPRI_CNT.load(Ordering::Relaxed);
    unsafe {
        core::arch::asm!("msr basepri, {}", in(reg) 0u32);
        asm::isb();
        for _ in 0..50 {
            asm::nop();
        }
    }
    let count_after_unmask = TIM2_BASEPRI_CNT.load(Ordering::Relaxed);
    if count_while_masked != 0 || count_after_unmask == 0 {
        FAIL_MASK.fetch_or(FAIL_BASEPRI, Ordering::Relaxed);
    }
    {
        let mut tx = Uart1Writer;
        let _ = write!(
            tx,
            "PRE_SVC:BASEPRI_MASKED={count_while_masked}:AFTER={count_after_unmask}\n"
        );
    }

    // Configure NVIC priorities: SysTick = 0xE0, PendSV = 0xF0, SVCall = 0x00
    // ARMv7-M ARM §B3.2.12 SHPR3 (0xE000_ED20)
    unsafe {
        core::ptr::write_volatile(0xE000_ED20 as *mut u32, (0xF0 << 16) | (0xE0 << 24));
        TASK_SP[0] = init_task_stack(&mut (*core::ptr::addr_of_mut!(STACK0)).0, task0_entry);
        TASK_SP[1] = init_task_stack(&mut (*core::ptr::addr_of_mut!(STACK1)).0, task1_entry);
    }

    // Configure SysTick 1 kHz (170_000 cycles at 170 MHz)
    // ARMv7-M ARM §B3.3.3-B3.3.5 SYST_CSR/SYST_RVR/SYST_CVR (0xE000_E010..0xE000_E018)
    unsafe {
        core::ptr::write_volatile(0xE000_E014 as *mut u32, 170_000 - 1); // RVR
        core::ptr::write_volatile(0xE000_E018 as *mut u32, 0);           // CVR
        core::ptr::write_volatile(0xE000_E010 as *mut u32, 0b111);       // ENABLE | TICKINT | CLKSOURCE
    }

    // Launch Task 0 via SVC (CONTROL.SPSEL will be 1 via EXC_RETURN=0xFFFFFFFD)
    unsafe {
        core::arch::asm!("svc #0");
    }

    loop {
        update_mailbox();
        asm::wfi();
    }
}
