pub mod address_space;
pub mod bus;
pub mod clock;
pub mod cpu;
pub mod cpu_backend;
pub mod execution;
pub mod image;
pub mod intc;
pub mod machine;
pub mod memory;
pub mod mmio;
pub mod pacer;
pub mod scheduler;
pub mod sim;
pub mod target;
pub mod time;

pub use address_space::{AddressSpace, AliasRegion, BitBandRegion, DispatchEnv, MemorySegment};
pub use bus::irq::{IrqCallback, IrqSource};
pub use bus::traits::{
    AnalogSink, AnalogSource, FrameUpdate, GpioListener, I2cSlave, ParallelDevice, SpiSlave,
    SystemBus, UartDevice,
};
pub use bus::{
    AccessWidth, AdcPeripheral, BusContext, BusContextStats, CanFrame, DacPeripheral,
    DmaController, DmaDataWidth, DmaDirection, DmaStreamConfig, DmaTransfer, FixedAnalogSource,
    FsmcBus, GpioNotifier, GpioPin, I2cBus, NoiseAnalogSource, SineAnalogSource, SpiBus, UartBus,
};
pub use clock::RccClockModel;
pub use cpu::{ArchitectureId, CpuArchitecture, CpuCore};
pub use cpu_backend::{CpuBackend, RunContext, StepOutcome, StopReason};
pub use execution::{
    StepBatchController, adc_regs_addrs, adc_sr_dr_addrs, gpio_idr_addr, gpio_port_letter,
    pin_to_adc_channel,
};
pub use image::{FirmwareFormat, FirmwareLoader};
pub use intc::{InterruptController, NullInterruptController, PendingException};
pub use machine::{
    META_GPIO_ANY, META_GPIO_BSRR, META_GPIO_ODR, META_I2C_CR1, META_I2C_DR, META_SPI_DATA,
    META_SPI_STATUS, META_USART_DATA, Machine, MachineBusInterface, MmioWriteEvent, SerialEvent,
};
pub use memory::{FirmwareImage, MemoryBlock};
pub use mmio::{DmaMemory, FallbackMmioBank, MmioPeripheral, SimContext};
pub use pacer::{PacingMode, RealTimePacer};
pub use scheduler::{EventScheduler, EventToken, PeriphId, ScheduledEvent};
pub use sim::{QuantumReport, SimMachine};
pub use target::{
    CpuType, InterruptSpec, MemoryRegion, MemoryRegionKind, PeripheralSpec, RegisterSpec,
    RegisterValueSet, TargetSpec,
};
pub use time::{
    ClockTree, SimTimePs, VirtualClock, cycles_to_ps, hz_to_period_ps, ms_to_ps, ns_to_ps,
    ps_to_cycles, us_to_ps,
};
