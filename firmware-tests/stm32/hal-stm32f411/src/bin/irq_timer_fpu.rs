#![no_std]
#![no_main]

use core::fmt::Write;
use core::sync::atomic::{AtomicU32, Ordering};
use cortex_m::asm;
use cortex_m_rt::{entry, exception, ExceptionFrame};
use panic_halt as _;
use stm32f4xx_hal::pac::{self, interrupt};
use stm32f4xx_hal::prelude::*;
use stm32f4xx_hal::rcc::Config;
use stm32f4xx_hal::serial::{Config as SerialConfig, Serial};

const MAILBOX_ADDR: *mut u32 = 0x2001_FF00 as *mut u32;
const PASS_MAGIC: u32 = 0xCAFE_4112;
const FAULT_MAGIC: u32 = 0xDEAD_FA01;
const STAGE_MASK_ALL: u32 = 0x07; // FPU | TIM2_IRQ | EXTI0

static TIM2_IRQS: AtomicU32 = AtomicU32::new(0);
static EXTI0_IRQS: AtomicU32 = AtomicU32::new(0);

#[inline(never)]
fn write_mailbox(magic: u32, info: u32, tim_irqs: u32, exti_irqs: u32) {
    unsafe {
        core::ptr::write_volatile(MAILBOX_ADDR, magic);
        core::ptr::write_volatile(MAILBOX_ADDR.add(1), info);
        core::ptr::write_volatile(MAILBOX_ADDR.add(2), tim_irqs);
        core::ptr::write_volatile(MAILBOX_ADDR.add(3), exti_irqs);
    }
}

#[interrupt]
fn TIM2() {
    let tim2 = unsafe { &*pac::TIM2::ptr() };
    if tim2.sr().read().uif().bit_is_set() {
        tim2.sr().modify(|_, w| w.uif().clear());
        TIM2_IRQS.fetch_add(1, Ordering::Relaxed);
    }
}

#[interrupt]
fn EXTI0() {
    let exti = unsafe { &*pac::EXTI::ptr() };
    if exti.pr().read().pr0().bit_is_set() {
        exti.pr().write(|w| w.pr0().clear_bit_by_one());
        let cnt = EXTI0_IRQS.fetch_add(1, Ordering::Relaxed) + 1;
        unsafe {
            core::ptr::write_volatile(MAILBOX_ADDR.add(3), cnt);
        }
    }
}

#[exception]
unsafe fn HardFault(_ef: &ExceptionFrame) -> ! {
    write_mailbox(
        FAULT_MAGIC,
        0xDEAD_0001,
        TIM2_IRQS.load(Ordering::Relaxed),
        EXTI0_IRQS.load(Ordering::Relaxed),
    );
    loop {
        asm::wfi();
    }
}

#[exception]
unsafe fn DefaultHandler(irqn: i16) {
    write_mailbox(
        FAULT_MAGIC,
        irqn as u32,
        TIM2_IRQS.load(Ordering::Relaxed),
        EXTI0_IRQS.load(Ordering::Relaxed),
    );
    loop {
        asm::wfi();
    }
}

#[inline(never)]
fn test_fpu_single_precision() -> (bool, bool) {
    // Check SCB->CPACR CP10 and CP11 full access (bits 23:20 == 0xF)
    // ARMv7-M ARM §B3.2.20 CPACR (0xE000_ED88)
    let cpacr: u32 = unsafe { core::ptr::read_volatile(0xE000_ED88 as *const u32) };
    let cpacr_ok = ((cpacr >> 20) & 0xF) == 0xF;

    let a: f32 = core::hint::black_box(3.5);
    let b: f32 = core::hint::black_box(2.25);
    let c: f32 = core::hint::black_box(1.125);
    let prod = a * b; // 7.875
    let sum = prod + c; // 9.0
    let quot = sum / core::hint::black_box(0.5); // 18.0
    let root_in: f32 = core::hint::black_box(16.0);
    let root_bits: u32;
    unsafe {
        // Execute Cortex-M4F hardware VSQRT.F32 directly (encoded via s0 to avoid sreg gate).
        // ARMv7-M ARM §A7.7.253 VSQRT.F32
        core::arch::asm!(
            "vmov s0, {in_bits}",
            "vsqrt.f32 s0, s0",
            "vmov {out_bits}, s0",
            in_bits = in(reg) root_in.to_bits(),
            out_bits = out(reg) root_bits,
            out("s0") _,
            options(nostack, nomem, preserves_flags),
        );
    }
    let root = f32::from_bits(root_bits);
    let result = quot + root; // 22.0
    let expected = 22.0f32;
    let diff = if result > expected {
        result - expected
    } else {
        expected - result
    };
    (cpacr_ok, diff < 1.0e-5)
}

#[entry]
fn main() -> ! {
    let dp = pac::Peripherals::take().unwrap();
    let _cp = cortex_m::Peripherals::take().unwrap();

    // HSE 8 MHz -> PLL 100 MHz (APB1 = 50 MHz, APB2 = 100 MHz)
    let mut rcc = dp.RCC.freeze(
        Config::hse(8.MHz())
            .sysclk(100.MHz())
            .pclk1(50.MHz())
            .pclk2(100.MHz()),
    );

    let gpioa = dp.GPIOA.split(&mut rcc);
    let tx_pin = gpioa.pa9.into_alternate();
    let rx_pin = gpioa.pa10.into_alternate();
    let (mut tx, _rx) = Serial::new(
        dp.USART1,
        (tx_pin, rx_pin),
        SerialConfig::default().baudrate(115_200.bps()),
        &mut rcc,
    )
    .unwrap()
    .split();

    let mut fail = 0u32;

    // 1. FPU single-precision check (CPACR, mul/add/div/sqrt)
    // Print CPACR status before running hardware VSQRT.F32 so UART records it even if VSQRT traps.
    // ARMv7-M ARM §B3.2.20 CPACR (0xE000_ED88)
    let cpacr_raw: u32 = unsafe { core::ptr::read_volatile(0xE000_ED88 as *const u32) };
    let _ = write!(tx, "CPACR=0x{cpacr_raw:08x}:");
    let (cpacr_ok, fpu_math_ok) = test_fpu_single_precision();
    let fpu_ok = cpacr_ok && fpu_math_ok;
    if !fpu_ok {
        fail |= 1 << 0;
    }

    // 2. EXTI0 (PA0 rising edge): software trigger first, keep armed for post-run --exti 0:rising
    let _pa0 = gpioa.pa0.into_floating_input();
    let rcc_reg = unsafe { &*pac::RCC::ptr() };
    rcc_reg.apb2enr().modify(|_, w| w.syscfgen().set_bit());
    dp.SYSCFG
        .exticr1()
        .modify(|_, w| unsafe { w.exti0().bits(0) }); // Port A
    dp.EXTI.rtsr().modify(|_, w| w.tr0().set_bit());
    dp.EXTI.ftsr().modify(|_, w| w.tr0().clear_bit());
    dp.EXTI.imr().modify(|_, w| w.mr0().set_bit());
    unsafe {
        pac::NVIC::unmask(pac::Interrupt::EXTI0);
    }

    // Software trigger EXTI0 inside main flow
    dp.EXTI.swier().write(|w| w.swier0().set_bit());
    asm::dsb();
    asm::isb();
    for _ in 0..32 {
        if EXTI0_IRQS.load(Ordering::Relaxed) >= 1 {
            break;
        }
        asm::nop();
    }
    let exti_sw_cnt = EXTI0_IRQS.load(Ordering::Relaxed);
    if exti_sw_cnt < 1 {
        fail |= 1 << 1;
    }

    // 3. TIM2 1 ms periodic update IRQ (RM0383: APB1=/2 => TIM2CLK = 2 * PCLK1 = 100 MHz)
    let pclk1_hz = rcc.clocks.pclk1().raw();
    let hclk_hz = rcc.clocks.hclk().raw();
    let tim2_clk_hz = if pclk1_hz < hclk_hz {
        pclk1_hz * 2
    } else {
        pclk1_hz
    };
    rcc_reg.apb1enr().modify(|_, w| w.tim2en().set_bit());
    rcc_reg.apb1rstr().modify(|_, w| w.tim2rst().set_bit());
    rcc_reg.apb1rstr().modify(|_, w| w.tim2rst().clear_bit());

    let psc = (tim2_clk_hz / 1_000_000).saturating_sub(1); // 1 MHz tick (1 us)
    dp.TIM2.psc().write(|w| unsafe { w.bits(psc) });
    dp.TIM2.arr().write(|w| unsafe { w.bits(1_000 - 1) }); // 1 ms period
    dp.TIM2.egr().write(|w| w.ug().set_bit());
    dp.TIM2.sr().write(|w| w.uif().clear());
    dp.TIM2.dier().modify(|_, w| w.uie().set_bit());
    unsafe {
        pac::NVIC::unmask(pac::Interrupt::TIM2);
    }
    dp.TIM2.cr1().modify(|_, w| w.cen().set_bit());

    // Wait for >= 3 TIM2 IRQs using WFI (checks virtual time advance & WFI wakeup)
    let mut wfi_loops = 0u32;
    while TIM2_IRQS.load(Ordering::Relaxed) < 3 {
        asm::wfi();
        wfi_loops += 1;
        if wfi_loops > 100 {
            break;
        }
    }
    let tim_cnt = TIM2_IRQS.load(Ordering::Relaxed);
    if tim_cnt < 3 {
        fail |= 1 << 2;
    }

    let _ = write!(
        tx,
        "HAL_F411_IRQ:TIM={tim_cnt}:FPU={}:EXTI={exti_sw_cnt}:",
        if fpu_ok { "OK" } else { "FAIL" }
    );
    if fail == 0 {
        let _ = tx.write_str("PASS\n");
    } else {
        let _ = write!(tx, "FAIL={fail:#x}\n");
    }

    // Leave TIM2 & EXTI0 armed; continuously mirror live counts to mailbox on wakeups
    loop {
        let t = TIM2_IRQS.load(Ordering::Relaxed);
        let e = EXTI0_IRQS.load(Ordering::Relaxed);
        let (magic, info) = if fail == 0 {
            (PASS_MAGIC, STAGE_MASK_ALL)
        } else {
            (0xDEAD_0000 | (fail & 0xFFFF), fail)
        };
        write_mailbox(magic, info, t, e);
        asm::wfi();
    }
}
