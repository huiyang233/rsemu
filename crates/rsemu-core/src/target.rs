//! SVD-derived register and peripheral metadata types used by `rsemu-svd` and `FallbackMmioBank`.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterSpec {
    pub name: String,
    pub address: u64,
    pub width_bits: u32,
    pub reset_value: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterruptSpec {
    pub name: String,
    pub value: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeripheralSpec {
    pub name: String,
    pub base_address: u64,
    pub registers: Vec<RegisterSpec>,
    pub interrupts: Vec<InterruptSpec>,
}
