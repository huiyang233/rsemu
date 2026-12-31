use rsemu_core::{
    AddressSpace, ClockTree, CpuBackend, InterruptController, MemorySegment, PendingException,
    SimMachine, StopReason,
};
use rsemu_cpu_unicorn::{Riscv32Profile, UnicornRiscv32};
use unicorn_engine::unicorn_const::RegisterRISCV;

const MSTATUS_MIE: u64 = 1 << 3;
const MSTATUS_MPP_MACHINE: u64 = 0b11 << 11;

struct OneShotIntc(Option<u32>);
impl InterruptController for OneShotIntc {
    fn raise_irq(&mut self, irq: u32) {
        self.0 = Some(irq);
    }
    fn lower_irq(&mut self, _irq: u32) {
        self.0 = None;
    }
    fn next_pending(&self) -> Option<PendingException> {
        self.0.map(|number| PendingException {
            number,
            priority: 1,
        })
    }
    fn acknowledge(&mut self, _exc_num: u32) {
        self.0 = None;
    }
    fn complete(&mut self, _exc_num: u32) {}
    fn has_wake_event(&self) -> bool {
        self.0.is_some()
    }
    fn reset(&mut self) {
        self.0 = None;
    }
}

#[test]
fn rv32_executes_instructions_and_handles_mret_interrupt() {
    let base = 0x4038_0000u64;
    let mut iram = MemorySegment::new("iram", base, 0x1000, true, true);
    let prog: &[(usize, u32)] = &[
        (0x00, 0x0050_0513),
        (0x04, 0x0075_0513),
        (0x08, 0x1050_0073),
        (0x0C, 0x0000_006F),
        (0x100, 0x02A0_0593),
        (0x104, 0x3020_0073),
    ];
    for &(off, word) in prog {
        iram.data[off..off + 4].copy_from_slice(&word.to_le_bytes());
    }
    let mut space = AddressSpace::new();
    space.add_segment(iram);

    let cpu = UnicornRiscv32::new(Riscv32Profile::Rv32Imc).unwrap();
    let mut clocks = ClockTree::new();
    clocks.set_hz("cpu", 160_000_000);
    let mut machine = SimMachine::new(
        Box::new(cpu),
        space,
        Box::new(OneShotIntc(None)),
        clocks,
        "cpu",
        base,
    );
    machine.reset().unwrap();

    let report = machine.step_quantum(16).unwrap();
    assert_eq!(report.stop_reason, StopReason::Wfi);
    assert_eq!(machine.read_reg(10).unwrap(), 12);
    assert_eq!(report.insns_executed, 3);

    let mut cpu2 = UnicornRiscv32::new(Riscv32Profile::Rv32Imc).unwrap();
    let mut space2 = AddressSpace::new();
    let mut iram2 = MemorySegment::new("iram", base, 0x1000, true, true);
    for &(off, word) in prog {
        iram2.data[off..off + 4].copy_from_slice(&word.to_le_bytes());
    }
    space2.add_segment(iram2);
    let mut clocks2 = ClockTree::new();
    clocks2.set_hz("cpu", 160_000_000);
    cpu2.reset(&space2, base).unwrap();
    cpu2.write_csr(RegisterRISCV::MTVEC, base + 0x100).unwrap();
    cpu2.write_csr(RegisterRISCV::MSTATUS, MSTATUS_MPP_MACHINE | MSTATUS_MIE)
        .unwrap();

    let mut machine2 = SimMachine::new(
        Box::new(cpu2),
        space2,
        Box::new(OneShotIntc(Some(3))),
        clocks2,
        "cpu",
        base,
    );
    let _ = machine2.step_quantum(16).unwrap();
    assert_eq!(machine2.read_reg(11).unwrap(), 42);
    assert_eq!(machine2.read_reg(10).unwrap(), 12);
}

#[test]
fn rv32_emulates_aux_debug_csrs_and_catches_pmp_handoff() {
    let base = 0x4038_0000u64;
    let mut iram = MemorySegment::new("iram", base, 0x1000, true, true);
    let prog: &[u32] = &[
        0x1230_0293,
        0x0040_006F,
        0x7A02_9073,
        0x0040_006F,
        0x7A00_2573,
        0x1050_0073,
    ];
    for (i, &w) in prog.iter().enumerate() {
        iram.data[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    let mut space = AddressSpace::new();
    space.add_segment(iram);

    let cpu = UnicornRiscv32::new(Riscv32Profile::Rv32Imc).unwrap();
    let mut clocks = ClockTree::new();
    clocks.set_hz("cpu", 160_000_000);
    let mut machine = SimMachine::new(
        Box::new(cpu),
        space,
        Box::new(OneShotIntc(None)),
        clocks,
        "cpu",
        base,
    );
    machine.reset().unwrap();
    let report = machine.step_quantum(16).unwrap();
    assert_eq!(report.stop_reason, StopReason::Wfi);
    assert_eq!(machine.read_reg(10).unwrap(), 0x123);
}
