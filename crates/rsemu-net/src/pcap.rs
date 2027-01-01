//! Optional libpcap writer recording raw 802.11 frames (`DLT_IEEE802_11 = 105`).

use std::path::Path;

use rsemu_core::SimTimePs;

#[cfg(feature = "native-net")]
mod inner {
    use std::fs::File;
    use std::io::{BufWriter, Write};
    use std::path::Path;

    use rsemu_core::SimTimePs;

    const PCAP_MAGIC_LE: u32 = 0xA1B2_C3D4;
    const PCAP_VERSION_MAJOR: u16 = 2;
    const PCAP_VERSION_MINOR: u16 = 4;
    const PCAP_SNAPLEN: u32 = 65_535;
    const DLT_IEEE802_11: u32 = 105;

    pub struct PcapWriter {
        writer: BufWriter<File>,
        warned: bool,
    }

    impl PcapWriter {
        pub fn create(path: &Path) -> Result<Self, String> {
            let file = File::create(path)
                .map_err(|e| format!("failed to create pcap file {}: {e}", path.display()))?;
            let mut writer = BufWriter::new(file);
            let mut hdr = Vec::with_capacity(24);
            hdr.extend_from_slice(&PCAP_MAGIC_LE.to_le_bytes());
            hdr.extend_from_slice(&PCAP_VERSION_MAJOR.to_le_bytes());
            hdr.extend_from_slice(&PCAP_VERSION_MINOR.to_le_bytes());
            hdr.extend_from_slice(&0i32.to_le_bytes()); // thiszone
            hdr.extend_from_slice(&0u32.to_le_bytes()); // sigfigs
            hdr.extend_from_slice(&PCAP_SNAPLEN.to_le_bytes());
            hdr.extend_from_slice(&DLT_IEEE802_11.to_le_bytes());
            writer
                .write_all(&hdr)
                .map_err(|e| format!("failed to write pcap header {}: {e}", path.display()))?;
            writer
                .flush()
                .map_err(|e| format!("failed to flush pcap header {}: {e}", path.display()))?;
            Ok(Self {
                writer,
                warned: false,
            })
        }

        pub fn record(&mut self, now_ps: SimTimePs, frame: &[u8]) {
            let total_us = now_ps / 1_000_000;
            let _ = self.write_packet_us(total_us, frame).map_err(|e| {
                if !self.warned {
                    self.warned = true;
                    tracing::warn!("pcap write failed: {e}");
                }
            });
        }

        pub fn write_packet_us(&mut self, total_us: u64, frame: &[u8]) -> Result<(), String> {
            let ts_sec = (total_us / 1_000_000) as u32;
            let ts_usec = (total_us % 1_000_000) as u32;
            let cap_len = frame.len().min(PCAP_SNAPLEN as usize);
            let orig_len = frame.len() as u32;

            let mut pkt_hdr = [0u8; 16];
            pkt_hdr[0..4].copy_from_slice(&ts_sec.to_le_bytes());
            pkt_hdr[4..8].copy_from_slice(&ts_usec.to_le_bytes());
            pkt_hdr[8..12].copy_from_slice(&(cap_len as u32).to_le_bytes());
            pkt_hdr[12..16].copy_from_slice(&orig_len.to_le_bytes());

            self.writer
                .write_all(&pkt_hdr)
                .and_then(|()| self.writer.write_all(&frame[..cap_len]))
                .and_then(|()| self.writer.flush())
                .map_err(|e| format!("pcap write failed: {e}"))
        }
    }

    pub fn write_pcap_file(path: &Path, packets: &[(u64, &[u8])]) -> Result<usize, String> {
        let mut w = PcapWriter::create(path)?;
        for &(time_us, frame) in packets {
            w.write_packet_us(time_us, frame)?;
        }
        Ok(packets.len())
    }
}

#[cfg(not(feature = "native-net"))]
mod inner {
    use std::path::Path;

    use rsemu_core::SimTimePs;

    pub struct PcapWriter;

    impl PcapWriter {
        pub fn create(path: &Path) -> Result<Self, String> {
            tracing::warn!(
                "pcap capture to {} requested but native-net feature is disabled",
                path.display()
            );
            Ok(Self)
        }

        pub fn record(&mut self, _now_ps: SimTimePs, _frame: &[u8]) {}
    }

    pub fn write_pcap_file(_path: &Path, _packets: &[(u64, &[u8])]) -> Result<usize, String> {
        Err("export_pcap requires native-net feature".to_string())
    }
}

/// Records raw 802.11 frames to a libpcap file when `native-net` is enabled.
pub struct PcapWriter(inner::PcapWriter);

impl PcapWriter {
    pub fn create(path: &Path) -> Result<Self, String> {
        inner::PcapWriter::create(path).map(Self)
    }

    pub fn record(&mut self, now_ps: SimTimePs, frame: &[u8]) {
        self.0.record(now_ps, frame);
    }
}

/// Writes buffered `(time_us, frame_bytes)` 802.11 records to a libpcap file.
pub fn write_pcap_file(path: &Path, packets: &[(u64, &[u8])]) -> Result<usize, String> {
    inner::write_pcap_file(path, packets)
}
