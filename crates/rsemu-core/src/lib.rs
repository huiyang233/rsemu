pub mod address_space;
pub mod bus;
pub mod cpu_backend;
pub mod image;
pub mod intc;
pub mod memory;
pub mod mmio;
pub mod multi_sim;
pub mod pacer;
pub mod scheduler;
pub mod sim;
pub mod target;
pub mod time;

pub use address_space::{
    AddressSpace, AliasRegion, BitBandRegion, DispatchEnv, MemorySegment, MmioAccessEntry,
};
pub use bus::traits::{
    AnalogSink, AnalogSource, CanNode, FrameUpdate, GpioListener, I2cSlave, LinkMedium,
    ParallelDevice, SpiSlave, UartDevice, WifiMedium, WifiRxFrame,
};
pub use bus::{AccessWidth, CanFrame};
pub use cpu_backend::{CpuBackend, RunContext, StepOutcome, StopReason};
pub use image::{FirmwareFormat, FirmwareLoader};
pub use intc::{InterruptController, NullInterruptController, PendingException};
pub use memory::{FirmwareImage, FirmwareSegment};
pub use mmio::{
    CoreControlOp, DmaMemory, DmaReqState, FallbackMmioBank, MmioBusAccess, MmioPeripheral,
    SimContext,
};
pub use multi_sim::{DEFAULT_SYNC_QUANTUM_PS, MultiMachine, MultiStepReport, SimNode};
pub use pacer::{PacingMode, RealTimePacer};
pub use scheduler::{EventScheduler, EventToken, PeriphId, ScheduledEvent};
pub use sim::{CoreSpec, QuantumReport, RunStats, SimMachine};
pub use target::{InterruptSpec, PeripheralSpec, RegisterSpec};
pub use time::{
    ClockTree, SimTimePs, VirtualClock, cycles_to_ps, hz_to_period_ps, ms_to_ps, ns_to_ps,
    ps_to_cycles, us_to_ps,
};
