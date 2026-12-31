//! Loaded firmware image representation (raw binary or ELF32 segments).

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirmwareSegment {
    pub load_address: u64,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirmwareImage {
    segments: Vec<FirmwareSegment>,
    entry_point: Option<u64>,
}

impl FirmwareImage {
    pub fn from_bin(load_address: u64, bytes: &[u8]) -> Self {
        Self {
            segments: vec![FirmwareSegment {
                load_address,
                bytes: bytes.to_vec(),
            }],
            entry_point: None,
        }
    }

    pub fn from_segments(segments: Vec<FirmwareSegment>) -> Self {
        Self {
            segments,
            entry_point: None,
        }
    }

    pub fn with_entry_point(mut self, entry: u64) -> Self {
        self.entry_point = Some(entry);
        self
    }

    pub fn entry_point(&self) -> Option<u64> {
        self.entry_point
    }

    pub fn segments(&self) -> &[FirmwareSegment] {
        &self.segments
    }
}
