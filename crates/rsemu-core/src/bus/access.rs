/// Access width for bus and MMIO operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessWidth {
    Byte,
    HalfWord,
    Word,
}

impl AccessWidth {
    /// Returns the access width in bytes (1, 2, or 4).
    pub const fn byte_len(self) -> usize {
        match self {
            Self::Byte => 1,
            Self::HalfWord => 2,
            Self::Word => 4,
        }
    }

    /// Converts a byte size (1, 2, or 4) into an `AccessWidth`.
    pub const fn from_bytes(bytes: usize) -> Self {
        match bytes {
            1 => Self::Byte,
            2 => Self::HalfWord,
            _ => Self::Word,
        }
    }

    /// Bit mask covering the valid low bits for this access width.
    pub const fn mask(self) -> u32 {
        match self {
            Self::Byte => 0xFF,
            Self::HalfWord => 0xFFFF,
            Self::Word => 0xFFFF_FFFF,
        }
    }
}

/// CAN frame (stub, for future CAN bus implementation).
#[derive(Debug, Clone)]
pub struct CanFrame {
    pub id: u32,
    pub ide: bool,
    pub rtr: bool,
    pub data: Vec<u8>,
}
