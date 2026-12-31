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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryBlock {
    base: u64,
    data: Vec<u8>,
    writable: bool,
}

impl MemoryBlock {
    pub fn new(base: u64, len: usize, writable: bool) -> Self {
        Self {
            base,
            data: vec![0; len],
            writable,
        }
    }

    pub fn base(&self) -> u64 {
        self.base
    }

    pub fn end(&self) -> u64 {
        self.base + self.data.len() as u64
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn writable(&self) -> bool {
        self.writable
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    pub fn contains(&self, addr: u64) -> bool {
        addr >= self.base && addr < self.end()
    }

    #[inline]
    pub fn read8(&self, addr: u64) -> Option<u8> {
        if !self.contains(addr) {
            return None;
        }
        let offset = (addr - self.base) as usize;
        // Safety rationale: contains() already verified addr is in range,
        // so offset < self.data.len() is guaranteed.
        Some(unsafe { *self.data.get_unchecked(offset) })
    }

    #[inline]
    pub fn read16(&self, addr: u64) -> Option<u16> {
        if addr < self.base || addr + 1 >= self.base + self.data.len() as u64 {
            return None;
        }
        let offset = (addr - self.base) as usize;
        let bytes = [self.data[offset], self.data[offset + 1]];
        Some(u16::from_le_bytes(bytes))
    }

    #[inline]
    pub fn read32(&self, addr: u64) -> Option<u32> {
        if addr < self.base || addr + 3 >= self.base + self.data.len() as u64 {
            return None;
        }
        let offset = (addr - self.base) as usize;
        let bytes = [
            self.data[offset],
            self.data[offset + 1],
            self.data[offset + 2],
            self.data[offset + 3],
        ];
        Some(u32::from_le_bytes(bytes))
    }

    #[inline]
    pub fn write8(&mut self, addr: u64, value: u8) -> Result<(), String> {
        if !self.writable {
            return Err(format!("write to read-only memory 0x{addr:08x}"));
        }
        let offset = self.offset_of(addr)?;
        self.data[offset] = value;
        Ok(())
    }

    #[inline]
    pub fn write16(&mut self, addr: u64, value: u16) -> Result<(), String> {
        if !self.writable {
            return Err(format!("write to read-only memory 0x{addr:08x}"));
        }
        if addr < self.base || addr + 1 >= self.base + self.data.len() as u64 {
            return Err(format!("address 0x{addr:08x} is outside memory block"));
        }
        let offset = (addr - self.base) as usize;
        let bytes = value.to_le_bytes();
        self.data[offset] = bytes[0];
        self.data[offset + 1] = bytes[1];
        Ok(())
    }

    #[inline]
    pub fn write32(&mut self, addr: u64, value: u32) -> Result<(), String> {
        if !self.writable {
            return Err(format!("write to read-only memory 0x{addr:08x}"));
        }
        if addr < self.base || addr + 3 >= self.base + self.data.len() as u64 {
            return Err(format!("address 0x{addr:08x} is outside memory block"));
        }
        let offset = (addr - self.base) as usize;
        let bytes = value.to_le_bytes();
        self.data[offset] = bytes[0];
        self.data[offset + 1] = bytes[1];
        self.data[offset + 2] = bytes[2];
        self.data[offset + 3] = bytes[3];
        Ok(())
    }

    pub fn load_bytes(&mut self, addr: u64, bytes: &[u8]) -> Result<(), String> {
        let start = self.offset_of(addr)?;
        let end = start + bytes.len();
        if end > self.data.len() {
            return Err(format!(
                "segment end 0x{:08x} exceeds memory block 0x{:08x}..0x{:08x}",
                addr + bytes.len() as u64,
                self.base,
                self.end()
            ));
        }

        self.data[start..end].copy_from_slice(bytes);
        Ok(())
    }

    fn offset_of(&self, addr: u64) -> Result<usize, String> {
        if !self.contains(addr) {
            return Err(format!("address 0x{addr:08x} is outside memory block"));
        }
        Ok((addr - self.base) as usize)
    }
}
