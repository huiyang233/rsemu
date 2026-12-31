use std::sync::{Arc, Mutex};

use rsemu_core::{
    AccessWidth, AddressSpace, ClockTree, MemorySegment, MmioPeripheral, NullInterruptController,
    SimContext, SimMachine, StopReason,
};
use rsemu_cpu_unicorn::{ArmMProfile, UnicornArmM};

#[test]
fn arm_m_executes_thumb_loop_and_counts_blocks() {
    let mut space = AddressSpace::new();
    let mut flash = vec![0u8; 0x1000];
    flash[0..4].copy_from_slice(&0x2000_1000u32.to_le_bytes());
    flash[4..8].copy_from_slice(&0x0800_0009u32.to_le_bytes());
    flash[8..10].copy_from_slice(&0x2001u16.to_le_bytes());
    flash[10..12].copy_from_slice(&0x3002u16.to_le_bytes());
    flash[12..14].copy_from_slice(&0xBF30u16.to_le_bytes());
    flash[14..16].copy_from_slice(&0xE7FEu16.to_le_bytes());

    let mut seg = MemorySegment::new("flash", 0x0800_0000, 0x1000, false, true);
    seg.data.copy_from_slice(&flash);
    space.add_segment(seg);
    space.add_segment(MemorySegment::new("sram", 0x2000_0000, 0x2000, true, false));

    let cpu = UnicornArmM::new(ArmMProfile::CortexM4).unwrap();
    let mut clocks = ClockTree::new();
    clocks.set_hz("cpu", 16_000_000);
    let mut machine = SimMachine::new(
        Box::new(cpu),
        space,
        Box::new(NullInterruptController),
        clocks,
        "cpu",
        0x0800_0000,
    );
    machine.reset().unwrap();
    let report = machine.step_quantum(16).unwrap();
    assert_eq!(report.stop_reason, StopReason::Wfi);
    assert_eq!(machine.read_reg(0).unwrap(), 3);
    assert_eq!(report.insns_executed, 3);
}

#[test]
fn arm_m_unmapped_mmio_write_and_read_execute_exactly_once() {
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

    let cpu = UnicornArmM::new(ArmMProfile::CortexM4).unwrap();
    let mut clocks = ClockTree::new();
    clocks.set_hz("cpu", 16_000_000);
    let mut machine = SimMachine::new(
        Box::new(cpu),
        space,
        Box::new(NullInterruptController),
        clocks,
        "cpu",
        0x0800_0000,
    );
    machine.reset().unwrap();
    let report = machine.step_quantum(32).unwrap();
    assert_eq!(report.stop_reason, StopReason::Wfi);
    assert_eq!(machine.read_reg(2).unwrap(), 0x55);
    assert_eq!(*counts.lock().unwrap(), (1, 1, 0x55));
}
