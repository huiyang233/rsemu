use std::sync::{Arc, Mutex};

use rsemu_core::{
    AccessWidth, AddressSpace, ClockTree, InterruptController, MemorySegment, MmioPeripheral,
    NullInterruptController, PendingException, SimContext, SimMachine, StopReason,
};
use rsemu_cpu_interp::{ArmMProfile, InterpArmM};

fn make_machine(profile: ArmMProfile, code: &[u16], init_sp: u32) -> SimMachine {
    let mut space = AddressSpace::new();
    let mut flash = vec![0u8; 0x2000];
    flash[0..4].copy_from_slice(&init_sp.to_le_bytes());
    flash[4..8].copy_from_slice(&0x0800_0009u32.to_le_bytes());
    for (i, hw) in code.iter().enumerate() {
        let off = 8 + i * 2;
        flash[off..off + 2].copy_from_slice(&hw.to_le_bytes());
    }
    let mut seg = MemorySegment::new("flash", 0x0800_0000, 0x2000, false, true);
    seg.data.copy_from_slice(&flash);
    space.add_segment(seg);
    space.add_segment(MemorySegment::new("sram", 0x2000_0000, 0x4000, true, false));
    let cpu = InterpArmM::new(profile).unwrap();
    let mut clocks = ClockTree::new();
    clocks.set_hz("cpu", 16_000_000);
    SimMachine::new(
        Box::new(cpu),
        space,
        Box::new(NullInterruptController),
        clocks,
        "cpu",
        0x0800_0000,
    )
}

#[test]
fn thumb16_alu_shifts_and_wfi_counting() {
    let code = [
        0x2001, // movs r0, #1
        0x07C0, // lsls r0, r0, #31
        0x1001, // asrs r1, r0, #0 (imm5=0 => #32)
        0x0802, // lsrs r2, r0, #0 (imm5=0 => #32)
        0xBF30, // wfi
        0xE7FE, // b .
    ];
    let mut m = make_machine(ArmMProfile::CortexM4, &code, 0x2000_1000);
    m.reset().unwrap();
    let rep = m.step_quantum(32).unwrap();
    assert_eq!(rep.stop_reason, StopReason::Wfi);
    assert_eq!(rep.insns_executed, 5);
    assert_eq!(m.read_reg(0).unwrap(), 0x8000_0000);
    assert_eq!(m.read_reg(1).unwrap(), 0xFFFF_FFFF);
    assert_eq!(m.read_reg(2).unwrap(), 0);
}

#[test]
fn it_block_prebake_and_flag_suppression() {
    let code = [
        0x2005, // movs r0, #5
        0x2105, // movs r1, #5
        0x4288, // cmp r0, r1
        0xBF07, // ittee eq
        0x3000, // addeq r0, #0 (in IT: must NOT update Z!)
        0x320A, // addeq r2, #10
        0x2363, // movne r3, #99
        0x2458, // movne r4, #88
        0xBF30, // wfi
    ];
    let mut m = make_machine(ArmMProfile::CortexM4, &code, 0x2000_1000);
    m.reset().unwrap();
    let rep = m.step_quantum(32).unwrap();
    assert_eq!(rep.stop_reason, StopReason::Wfi);
    assert_eq!(rep.insns_executed, 9);
    assert_eq!(m.read_reg(0).unwrap(), 5);
    assert_eq!(m.read_reg(2).unwrap(), 10);
    assert_eq!(m.read_reg(3).unwrap(), 0);
    assert_eq!(m.read_reg(4).unwrap(), 0);
}

#[test]
fn thumb2_movw_movt_mul_div_and_expanded_imm_carry() {
    let code = [
        0xF64B, 0x60EF, // movw r0, #0xBEEF
        0xF6CD, 0x60AD, // movt r0, #0xDEAD
        0xF05F, 0x4100, // movs.w r1, #0x8000_0000
        0xF240, 0x020A, // movw r2, #10
        0xF240, 0x0300, // movw r3, #0
        0xFBB2, 0xF4F3, // udiv r4, r2, r3
        0xFB92, 0xF5F3, // sdiv r5, r2, r3
        0xF240, 0x36E8, // movw r6, #1000
        0xF240, 0x0707, // movw r7, #7
        0xFBB6, 0xF8F7, // udiv r8, r6, r7
        0xFBA0, 0x9A06, // umull r9, r10, r0, r6
        0xBF30, // wfi
    ];
    let mut m = make_machine(ArmMProfile::CortexM4, &code, 0x2000_1000);
    m.reset().unwrap();
    let rep = m.step_quantum(64).unwrap();
    assert_eq!(rep.stop_reason, StopReason::Wfi);
    assert_eq!(m.read_reg(0).unwrap(), 0xDEAD_BEEF);
    assert_eq!(m.read_reg(1).unwrap(), 0x8000_0000);
    assert_eq!(m.read_reg(4).unwrap(), 0);
    assert_eq!(m.read_reg(5).unwrap(), 0);
    assert_eq!(m.read_reg(8).unwrap(), 142);
    let prod = 0xDEAD_BEEFu64 * 1000u64;
    assert_eq!(m.read_reg(9).unwrap(), u64::from(prod as u32));
    assert_eq!(m.read_reg(10).unwrap(), prod >> 32);
}

#[test]
fn thumb2_ldrex_strex_and_clrex() {
    let code = [
        0xF240, 0x0000, // movw r0, #0x0000
        0xF2C2, 0x0000, // movt r0, #0x2000
        0x2142, // movs r1, #0x42
        0x2277, // movs r2, #0x77
        0xE850, 0x3F00, // ldrex r3, [r0]
        0xE840, 0x1400, // strex r4, r1, [r0] -> success (0)
        0xE840, 0x2500, // strex r5, r2, [r0] -> fail (1)
        0xE850, 0x6F00, // ldrex r6, [r0] -> reads 0x42
        0xF3BF, 0x8F2F, // clrex
        0xE840, 0x2700, // strex r7, r2, [r0] -> fail (1)
        0xBF30, // wfi
    ];
    let mut m = make_machine(ArmMProfile::CortexM4, &code, 0x2000_1000);
    m.reset().unwrap();
    let rep = m.step_quantum(64).unwrap();
    assert_eq!(rep.stop_reason, StopReason::Wfi);
    assert_eq!(m.read_reg(4).unwrap(), 0);
    assert_eq!(m.read_reg(5).unwrap(), 1);
    assert_eq!(m.read_reg(6).unwrap(), 0x42);
    assert_eq!(m.read_reg(7).unwrap(), 1);
}

#[test]
fn ldm_stm_writeback_rules_and_tbb() {
    let code = [
        0xF240, 0x0000, // movw r0, #0x0000
        0xF2C2, 0x0000, // movt r0, #0x2000
        0x2199, // movs r1, #0x99
        0xC003, // stmia r0!, {r0, r1}
        0x2201, // movs r2, #1
        0xE8DF, 0xF002, // tbb [pc, r2]
        0x0201, // table bytes: idx0=1, idx1=2
        0x23FF, // skipped
        0x2355, // target
        0xBF30, // wfi
    ];
    let mut m = make_machine(ArmMProfile::CortexM4, &code, 0x2000_1000);
    m.reset().unwrap();
    let rep = m.step_quantum(64).unwrap();
    assert_eq!(rep.stop_reason, StopReason::Wfi);
    assert_eq!(m.read_reg(0).unwrap(), 0x2000_0008);
    let mut buf = [0u8; 8];
    m.read_mem(0x2000_0000, &mut buf).unwrap();
    assert_eq!(
        u32::from_le_bytes(buf[0..4].try_into().unwrap()),
        0x2000_0000
    );
    assert_eq!(u32::from_le_bytes(buf[4..8].try_into().unwrap()), 0x99);
    assert_eq!(m.read_reg(3).unwrap(), 0x55);
}

#[test]
fn exception_stack_align_bit9_and_exc_return() {
    struct RecordingIntc {
        pending: Arc<Mutex<Option<PendingException>>>,
        completed: Arc<Mutex<Vec<u32>>>,
    }
    impl InterruptController for RecordingIntc {
        fn raise_irq(&mut self, _irq: u32) {}
        fn lower_irq(&mut self, _irq: u32) {}
        fn next_pending(&self) -> Option<PendingException> {
            *self.pending.lock().unwrap()
        }
        fn acknowledge(&mut self, _exc_num: u32) {
            *self.pending.lock().unwrap() = None;
        }
        fn complete(&mut self, exc: u32) {
            self.completed.lock().unwrap().push(exc);
        }
        fn has_wake_event(&self) -> bool {
            self.pending.lock().unwrap().is_some()
        }
        fn reset(&mut self) {
            *self.pending.lock().unwrap() = None;
            self.completed.lock().unwrap().clear();
        }
    }

    let pending = Arc::new(Mutex::new(None));
    let completed = Arc::new(Mutex::new(Vec::new()));
    let mut space = AddressSpace::new();
    let mut flash = vec![0u8; 0x2000];
    // Deliberately 4-byte aligned SP to verify bit 9 stacking pad restoration.
    flash[0..4].copy_from_slice(&0x2000_1004u32.to_le_bytes());
    flash[4..8].copy_from_slice(&0x0800_0081u32.to_le_bytes());
    flash[16 * 4..16 * 4 + 4].copy_from_slice(&0x0800_00C1u32.to_le_bytes());
    flash[0x80..0x82].copy_from_slice(&0x2007u16.to_le_bytes());
    flash[0x82..0x84].copy_from_slice(&0xBF30u16.to_le_bytes());
    flash[0x84..0x86].copy_from_slice(&0xE7FEu16.to_le_bytes());
    flash[0xC0..0xC2].copy_from_slice(&0x2444u16.to_le_bytes());
    flash[0xC2..0xC4].copy_from_slice(&0x4770u16.to_le_bytes());

    let mut seg = MemorySegment::new("flash", 0x0800_0000, 0x2000, false, true);
    seg.data.copy_from_slice(&flash);
    space.add_segment(seg);
    space.add_segment(MemorySegment::new("sram", 0x2000_0000, 0x4000, true, false));

    let cpu = InterpArmM::new(ArmMProfile::CortexM4).unwrap();
    let mut clocks = ClockTree::new();
    clocks.set_hz("cpu", 16_000_000);
    let mut m = SimMachine::new(
        Box::new(cpu),
        space,
        Box::new(RecordingIntc {
            pending: pending.clone(),
            completed: completed.clone(),
        }),
        clocks,
        "cpu",
        0x0800_0000,
    );
    m.reset().unwrap();
    *pending.lock().unwrap() = Some(PendingException {
        number: 16,
        priority: 0x20,
    });
    for _ in 0..4 {
        let _ = m.step_quantum(16).unwrap();
    }
    assert_eq!(m.read_reg(4).unwrap(), 0x44);
    assert_eq!(m.sp(), 0x2000_1004);
    assert_eq!(*completed.lock().unwrap(), vec![16]);
}

#[test]
fn mmio_write_and_read_execute_exactly_once() {
    struct CountingPeriph(Arc<Mutex<(u32, u32, u32)>>);
    impl MmioPeripheral for CountingPeriph {
        fn name(&self) -> &str {
            "CNT"
        }
        fn read(&mut self, _offset: u64, _width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
            let mut g = self.0.lock().unwrap();
            g.1 += 1;
            g.2
        }
        fn write(
            &mut self,
            _offset: u64,
            _width: AccessWidth,
            value: u32,
            _ctx: &mut SimContext<'_>,
        ) {
            let mut g = self.0.lock().unwrap();
            g.0 += 1;
            g.2 = value;
        }
    }

    let counts = Arc::new(Mutex::new((0u32, 0u32, 0u32)));
    let mut space = AddressSpace::new();
    let mut flash = vec![0u8; 0x1000];
    flash[0..4].copy_from_slice(&0x2000_1000u32.to_le_bytes());
    flash[4..8].copy_from_slice(&0x0800_0009u32.to_le_bytes());
    flash[8..10].copy_from_slice(&0x4902u16.to_le_bytes());
    flash[10..12].copy_from_slice(&0x2055u16.to_le_bytes());
    flash[12..14].copy_from_slice(&0x6008u16.to_le_bytes());
    flash[14..16].copy_from_slice(&0x680Au16.to_le_bytes());
    flash[16..18].copy_from_slice(&0xBF30u16.to_le_bytes());
    flash[18..20].copy_from_slice(&0xE7FEu16.to_le_bytes());
    flash[20..24].copy_from_slice(&0x4000_1000u32.to_le_bytes());

    let mut seg = MemorySegment::new("flash", 0x0800_0000, 0x1000, false, true);
    seg.data.copy_from_slice(&flash);
    space.add_segment(seg);
    space.add_segment(MemorySegment::new("sram", 0x2000_0000, 0x2000, true, false));
    space.register_peripheral(0x4000_1000, 0x100, Box::new(CountingPeriph(counts.clone())));

    let cpu = InterpArmM::new(ArmMProfile::CortexM4).unwrap();
    let mut clocks = ClockTree::new();
    clocks.set_hz("cpu", 16_000_000);
    let mut m = SimMachine::new(
        Box::new(cpu),
        space,
        Box::new(NullInterruptController),
        clocks,
        "cpu",
        0x0800_0000,
    );
    m.reset().unwrap();
    let rep = m.step_quantum(32).unwrap();
    assert_eq!(rep.stop_reason, StopReason::Wfi);
    assert_eq!(m.read_reg(2).unwrap(), 0x55);
    assert_eq!(*counts.lock().unwrap(), (1, 1, 0x55));
}
