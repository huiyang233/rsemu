#![no_std]
#![no_main]
#![feature(asm_experimental_arch)]

use core::fmt::Write;
use core::ptr::addr_of_mut;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use esp_hal::main;
use esp_hal::system::{Cpu, CpuControl, Stack};
use esp_hal::uart::{Config as UartConfig, Uart};

const RESULT_ADDR: *mut u32 = 0x3FCF_F000 as *mut u32;
const PINGPONG_ROUNDS: u32 = 20;
const TOTAL_JOBS: u32 = 64;

static mut APP_CORE_STACK: Stack<8192> = Stack::new();

static CORE0_ID: AtomicU32 = AtomicU32::new(0xFF);
static CORE1_ID: AtomicU32 = AtomicU32::new(0xFF);
static CORE1_READY: AtomicBool = AtomicBool::new(false);
static CORE1_DONE: AtomicBool = AtomicBool::new(false);

// Cooperative ping-pong state: even => Core 0 turn, odd => Core 1 turn
static TURN: AtomicU32 = AtomicU32::new(0);
static PINGPONG_SUM: AtomicU32 = AtomicU32::new(0);

// Shared work-queue + CAS spinlock protected accumulator
static NEXT_JOB: AtomicU32 = AtomicU32::new(0);
static SPINLOCK: AtomicBool = AtomicBool::new(false);
static JOB_SUM: AtomicU32 = AtomicU32::new(0);
static CORE0_JOBS: AtomicU32 = AtomicU32::new(0);
static CORE1_JOBS: AtomicU32 = AtomicU32::new(0);

#[inline(always)]
fn spin_lock() {
    while SPINLOCK
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
}

#[inline(always)]
fn spin_unlock() {
    SPINLOCK.store(false, Ordering::Release);
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    unsafe {
        core::ptr::write_volatile(RESULT_ADDR, 0xDEAD_BAD0);
    }
    loop {
        unsafe { core::arch::asm!("waiti 0") };
    }
}

fn finish(fail_mask: u32) -> ! {
    let code = if fail_mask == 0 {
        0xCAFE_535C
    } else {
        0xDEAD_0000 | (fail_mask & 0xFFFF)
    };
    unsafe {
        core::ptr::write_volatile(RESULT_ADDR, code);
        core::ptr::write_volatile(RESULT_ADDR.add(1), fail_mask);
        core::ptr::write_volatile(RESULT_ADDR.add(2), CORE0_JOBS.load(Ordering::Relaxed));
        core::ptr::write_volatile(RESULT_ADDR.add(3), CORE1_JOBS.load(Ordering::Relaxed));
    }
    loop {
        unsafe { core::arch::asm!("waiti 0") };
    }
}

fn run_work_queue(is_core1: bool) {
    loop {
        let job = NEXT_JOB.fetch_add(1, Ordering::AcqRel);
        if job >= TOTAL_JOBS {
            break;
        }
        // Compute a job-specific contribution (1..=TOTAL_JOBS)
        let val = job + 1;
        spin_lock();
        let cur = JOB_SUM.load(Ordering::Relaxed);
        JOB_SUM.store(cur + val, Ordering::Relaxed);
        spin_unlock();

        if is_core1 {
            CORE1_JOBS.fetch_add(1, Ordering::Relaxed);
        } else {
            CORE0_JOBS.fetch_add(1, Ordering::Relaxed);
        }
        // Encourage interleaving between cores
        core::hint::spin_loop();
    }
}

#[main]
fn main() -> ! {
    let peripherals = esp_hal::init(esp_hal::Config::default());
    let mut uart = Uart::new(peripherals.UART0, UartConfig::default()).unwrap();
    let mut cpu_control = CpuControl::new(peripherals.CPU_CTRL);
    let mut fail = 0u32;

    CORE0_ID.store(Cpu::current() as u32, Ordering::Release);

    let _guard = cpu_control
        .start_app_core(unsafe { &mut *addr_of_mut!(APP_CORE_STACK) }, || {
            CORE1_ID.store(Cpu::current() as u32, Ordering::Release);
            CORE1_READY.store(true, Ordering::Release);

            // Phase 1: Ping-pong handoff (odd turns)
            for round in 0..PINGPONG_ROUNDS {
                let target = round * 2 + 1;
                while TURN.load(Ordering::Acquire) != target {
                    core::hint::spin_loop();
                }
                PINGPONG_SUM.fetch_add(10, Ordering::AcqRel);
                TURN.store(target + 1, Ordering::Release);
            }

            // Phase 2: Shared work queue scheduling
            run_work_queue(true);
            CORE1_DONE.store(true, Ordering::Release);
        })
        .unwrap();

    // Wait for Core 1 online
    let mut spins = 0u32;
    while !CORE1_READY.load(Ordering::Acquire) && spins < 1_000_000 {
        spins += 1;
        core::hint::spin_loop();
    }
    if !CORE1_READY.load(Ordering::Acquire) {
        fail |= 1 << 0;
    } else {
        // Phase 1: Ping-pong handoff (even turns)
        for round in 0..PINGPONG_ROUNDS {
            let target = round * 2;
            let mut s = 0u32;
            while TURN.load(Ordering::Acquire) != target && s < 1_000_000 {
                s += 1;
                core::hint::spin_loop();
            }
            if TURN.load(Ordering::Acquire) != target {
                fail |= 1 << 1;
                break;
            }
            PINGPONG_SUM.fetch_add(1, Ordering::AcqRel);
            TURN.store(target + 1, Ordering::Release);
        }

        // Phase 2: Shared work queue scheduling
        run_work_queue(false);

        let mut done_spins = 0u32;
        while !CORE1_DONE.load(Ordering::Acquire) && done_spins < 1_000_000 {
            done_spins += 1;
            core::hint::spin_loop();
        }
        if !CORE1_DONE.load(Ordering::Acquire) {
            fail |= 1 << 2;
        }
    }

    let c0_id = CORE0_ID.load(Ordering::Acquire);
    let c1_id = CORE1_ID.load(Ordering::Acquire);
    if c0_id != 0 || c1_id != 1 {
        fail |= 1 << 3;
    }

    let pp_sum = PINGPONG_SUM.load(Ordering::Acquire);
    if pp_sum != PINGPONG_ROUNDS * 11 {
        fail |= 1 << 4;
    }

    let c0_jobs = CORE0_JOBS.load(Ordering::Acquire);
    let c1_jobs = CORE1_JOBS.load(Ordering::Acquire);
    let job_sum = JOB_SUM.load(Ordering::Acquire);
    let expected_sum = TOTAL_JOBS * (TOTAL_JOBS + 1) / 2;
    if c0_jobs + c1_jobs != TOTAL_JOBS || job_sum != expected_sum {
        fail |= 1 << 5;
    }
    if c0_jobs == 0 || c1_jobs == 0 {
        fail |= 1 << 6;
    }

    if fail == 0 {
        let _ = write!(
            uart,
            "HAL_S3_SMP_SCHED:C0={c0_jobs}:C1={c1_jobs}:ROUNDS={PINGPONG_ROUNDS}:SUM={job_sum}:PASS\n"
        );
    } else {
        let _ = write!(
            uart,
            "HAL_S3_SMP_SCHED:ID0={c0_id}:ID1={c1_id}:C0={c0_jobs}:C1={c1_jobs}:PP={pp_sum}:SUM={job_sum}:FAIL={fail:#x}\n"
        );
    }
    let _ = uart.flush();
    finish(fail);
}
