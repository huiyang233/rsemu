//! Pure-Rust `#![no_std]` WPA2-PSK cryptographic primitives (SHA-1, HMAC-SHA1, PBKDF2,
//! PRF-384, AES-128, CCMP) and EAPOL-Key helpers.
//!
//! Zero `alloc`, zero `unsafe`, zero external dependencies. Designed for minimal stack usage
//! on bare-metal ESP32-C3 (RV32IMC).

pub const PBKDF2_DEFAULT_ITERATIONS: u32 = 4096;
pub const ETHERTYPE_EAPOL: u16 = 0x888E;

pub const KEY_INFO_DESC_VER_HMAC_SHA1_AES: u16 = 2;
pub const KEY_INFO_TYPE_PAIRWISE: u16 = 1 << 3;
pub const KEY_INFO_INSTALL: u16 = 1 << 6;
pub const KEY_INFO_ACK: u16 = 1 << 7;
pub const KEY_INFO_MIC: u16 = 1 << 8;
pub const KEY_INFO_SECURE: u16 = 1 << 9;

/// Standard 20-byte RSN IE payload (Tag 48 body): WPA2-PSK + CCMP-128 pairwise/group.
pub const RSN_IE_WPA2_CCMP: [u8; 20] = [
    0x01, 0x00, // version 1
    0x00, 0x0F, 0xAC, 0x04, // group cipher: CCMP
    0x01, 0x00, // 1 pairwise cipher
    0x00, 0x0F, 0xAC, 0x04, // pairwise cipher: CCMP
    0x01, 0x00, // 1 AKM suite
    0x00, 0x0F, 0xAC, 0x02, // AKM: PSK
    0x00, 0x00, // RSN capabilities
];

/// Full TLV-encoded RSN IE (`[48, 20, RSN_IE_WPA2_CCMP...]`).
pub const RSN_IE_WPA2_CCMP_TLV: [u8; 22] = {
    let mut tlv = [0u8; 22];
    tlv[0] = 48;
    tlv[1] = 20;
    let mut i = 0;
    while i < 20 {
        tlv[2 + i] = RSN_IE_WPA2_CCMP[i];
        i += 1;
    }
    tlv
};

/// Pairwise Transient Key (IEEE 802.11i PRF-384).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Ptk {
    pub kck: [u8; 16],
    pub kek: [u8; 16],
    pub tk: [u8; 16],
}

/// Parsed EAPOL-Key (RSN descriptor type 2) header fields.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct EapolKeyHeader {
    pub version: u8,
    pub key_info: u16,
    pub key_length: u16,
    pub replay_counter: u64,
    pub nonce: [u8; 32],
    pub key_iv: [u8; 16],
    pub key_rsc: [u8; 8],
    pub key_id: [u8; 8],
    pub mic: [u8; 16],
    pub key_data_len: u16,
    pub total_len: usize,
}

// ---------------------------------------------------------------------------
// Streaming SHA-1 (FIPS 180-4) with 16-word circular schedule (low stack)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub struct Sha1 {
    h: [u32; 5],
    block: [u8; 64],
    block_len: usize,
    total_len: u64,
}

impl Sha1 {
    pub const fn new() -> Self {
        Self {
            h: [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0],
            block: [0u8; 64],
            block_len: 0,
            total_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.block_len > 0 {
            let need = 64 - self.block_len;
            if data.len() < need {
                self.block[self.block_len..self.block_len + data.len()].copy_from_slice(data);
                self.block_len += data.len();
                return;
            }
            self.block[self.block_len..64].copy_from_slice(&data[..need]);
            let blk = self.block;
            self.compress(&blk);
            self.block_len = 0;
            data = &data[need..];
        }
        while data.len() >= 64 {
            let (chunk, rest) = data.split_at(64);
            let mut blk = [0u8; 64];
            blk.copy_from_slice(chunk);
            self.compress(&blk);
            data = rest;
        }
        if !data.is_empty() {
            self.block[..data.len()].copy_from_slice(data);
            self.block_len = data.len();
        }
    }

    #[inline]
    pub fn update_zeros(&mut self, mut count: usize) {
        const ZEROS: [u8; 16] = [0u8; 16];
        while count > 0 {
            let n = count.min(ZEROS.len());
            self.update(&ZEROS[..n]);
            count -= n;
        }
    }

    pub fn finalize(mut self) -> [u8; 20] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.block[self.block_len] = 0x80;
        self.block_len += 1;
        if self.block_len > 56 {
            self.block[self.block_len..64].fill(0);
            let blk = self.block;
            self.compress(&blk);
            self.block_len = 0;
        }
        self.block[self.block_len..56].fill(0);
        self.block[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let blk = self.block;
        self.compress(&blk);

        let mut out = [0u8; 20];
        let mut i = 0;
        while i < 5 {
            out[i * 4..i * 4 + 4].copy_from_slice(&self.h[i].to_be_bytes());
            i += 1;
        }
        out
    }

    fn compress(&mut self, chunk: &[u8; 64]) {
        let mut w = [0u32; 16];
        let mut i = 0;
        while i < 16 {
            let o = i * 4;
            w[i] = u32::from_be_bytes([chunk[o], chunk[o + 1], chunk[o + 2], chunk[o + 3]]);
            i += 1;
        }
        let (mut a, mut b, mut c, mut d, mut e) =
            (self.h[0], self.h[1], self.h[2], self.h[3], self.h[4]);
        let mut t = 0;
        while t < 80 {
            let idx = t & 15;
            let wt = if t < 16 {
                w[idx]
            } else {
                let v = (w[(t + 13) & 15] ^ w[(t + 8) & 15] ^ w[(t + 2) & 15] ^ w[idx])
                    .rotate_left(1);
                w[idx] = v;
                v
            };
            let (f, k) = if t < 20 {
                ((b & c) | ((!b) & d), 0x5A827999u32)
            } else if t < 40 {
                (b ^ c ^ d, 0x6ED9EBA1u32)
            } else if t < 60 {
                ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32)
            } else {
                (b ^ c ^ d, 0xCA62C1D6u32)
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wt);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
            t += 1;
        }
        self.h[0] = self.h[0].wrapping_add(a);
        self.h[1] = self.h[1].wrapping_add(b);
        self.h[2] = self.h[2].wrapping_add(c);
        self.h[3] = self.h[3].wrapping_add(d);
        self.h[4] = self.h[4].wrapping_add(e);
    }
}

pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut s = Sha1::new();
    s.update(data);
    s.finalize()
}

// ---------------------------------------------------------------------------
// HMAC-SHA1 (RFC 2104), PBKDF2-HMAC-SHA1 (RFC 2898), IEEE 802.11i PRF-384
// ---------------------------------------------------------------------------

/// Precomputed HMAC-SHA1 key midstates for fast PBKDF2 loops.
#[derive(Clone, Copy)]
struct HmacMidstate {
    inner: Sha1,
    outer: Sha1,
}

impl HmacMidstate {
    fn new(key: &[u8]) -> Self {
        let mut k = [0u8; 64];
        if key.len() > 64 {
            k[..20].copy_from_slice(&sha1(key));
        } else {
            k[..key.len()].copy_from_slice(key);
        }
        let mut ipad = [0u8; 64];
        let mut opad = [0u8; 64];
        let mut i = 0;
        while i < 64 {
            ipad[i] = k[i] ^ 0x36;
            opad[i] = k[i] ^ 0x5C;
            i += 1;
        }
        let mut inner = Sha1::new();
        inner.update(&ipad);
        let mut outer = Sha1::new();
        outer.update(&opad);
        Self { inner, outer }
    }

    #[inline]
    fn mac_slice(&self, msg: &[u8]) -> [u8; 20] {
        let mut inner = self.inner;
        inner.update(msg);
        let inner_hash = inner.finalize();
        let mut outer = self.outer;
        outer.update(&inner_hash);
        outer.finalize()
    }
}

pub fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
    HmacMidstate::new(key).mac_slice(msg)
}

pub fn pbkdf2_hmac_sha1(passphrase: &[u8], ssid: &[u8], iterations: u32) -> [u8; 32] {
    let iters = if iterations == 0 { 1 } else { iterations };
    let mid = HmacMidstate::new(passphrase);
    let mut dk = [0u8; 32];
    let mut block_idx = 1u32;
    while block_idx <= 2 {
        let mut inner = mid.inner;
        inner.update(ssid);
        inner.update(&block_idx.to_be_bytes());
        let inner_hash = inner.finalize();
        let mut outer = mid.outer;
        outer.update(&inner_hash);
        let mut u = outer.finalize();
        let mut t = u;
        let mut i = 1u32;
        while i < iters {
            u = mid.mac_slice(&u);
            let mut j = 0;
            while j < 20 {
                t[j] ^= u[j];
                j += 1;
            }
            i += 1;
        }
        if block_idx == 1 {
            dk[..20].copy_from_slice(&t);
        } else {
            dk[20..32].copy_from_slice(&t[..12]);
        }
        block_idx += 1;
    }
    dk
}

pub fn derive_ptk(
    pmk: &[u8; 32],
    aa: &[u8; 6],
    spa: &[u8; 6],
    anonce: &[u8; 32],
    snonce: &[u8; 32],
) -> Ptk {
    const LABEL: &[u8] = b"Pairwise key expansion\0";
    let (mac_lo, mac_hi) = if aa <= spa { (aa, spa) } else { (spa, aa) };
    let (n_lo, n_hi) = if anonce <= snonce {
        (anonce, snonce)
    } else {
        (snonce, anonce)
    };
    let mid = HmacMidstate::new(pmk);
    let mut raw = [0u8; 60];
    let mut i = 0u8;
    while i < 3 {
        let mut inner = mid.inner;
        inner.update(LABEL);
        inner.update(mac_lo);
        inner.update(mac_hi);
        inner.update(n_lo);
        inner.update(n_hi);
        inner.update(&[i]);
        let inner_hash = inner.finalize();
        let mut outer = mid.outer;
        outer.update(&inner_hash);
        let h = outer.finalize();
        let off = (i as usize) * 20;
        raw[off..off + 20].copy_from_slice(&h);
        i += 1;
    }
    let mut ptk = Ptk {
        kck: [0u8; 16],
        kek: [0u8; 16],
        tk: [0u8; 16],
    };
    ptk.kck.copy_from_slice(&raw[0..16]);
    ptk.kek.copy_from_slice(&raw[16..32]);
    ptk.tk.copy_from_slice(&raw[32..48]);
    ptk
}

// ---------------------------------------------------------------------------
// FIPS-197 AES-128 (on-the-fly key schedule, minimal stack)
// ---------------------------------------------------------------------------

const SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

const RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1B, 0x36];

#[inline]
fn xtime(x: u8) -> u8 {
    (x << 1) ^ (((x >> 7) & 1) * 0x1B)
}

#[inline]
fn next_round_key(rk: &mut [u8; 16], round: usize) {
    rk[0] ^= SBOX[rk[13] as usize] ^ RCON[round - 1];
    rk[1] ^= SBOX[rk[14] as usize];
    rk[2] ^= SBOX[rk[15] as usize];
    rk[3] ^= SBOX[rk[12] as usize];
    let mut i = 4;
    while i < 16 {
        rk[i] ^= rk[i - 4];
        i += 1;
    }
}

#[inline]
fn add_round_key(state: &mut [u8; 16], rk: &[u8; 16]) {
    let mut i = 0;
    while i < 16 {
        state[i] ^= rk[i];
        i += 1;
    }
}

pub fn aes128_encrypt_block(key: &[u8; 16], block: &[u8; 16]) -> [u8; 16] {
    let mut rk = *key;
    let mut s = *block;
    add_round_key(&mut s, &rk);
    let mut r = 1;
    while r <= 10 {
        let mut i = 0;
        while i < 16 {
            s[i] = SBOX[s[i] as usize];
            i += 1;
        }
        // ShiftRows
        s = [
            s[0], s[5], s[10], s[15], s[4], s[9], s[14], s[3], s[8], s[13], s[2], s[7], s[12],
            s[1], s[6], s[11],
        ];
        if r < 10 {
            let mut c = 0;
            while c < 16 {
                let a0 = s[c];
                let a1 = s[c + 1];
                let a2 = s[c + 2];
                let a3 = s[c + 3];
                let t = a0 ^ a1 ^ a2 ^ a3;
                s[c] = a0 ^ t ^ xtime(a0 ^ a1);
                s[c + 1] = a1 ^ t ^ xtime(a1 ^ a2);
                s[c + 2] = a2 ^ t ^ xtime(a2 ^ a3);
                s[c + 3] = a3 ^ t ^ xtime(a3 ^ a0);
                c += 4;
            }
        }
        next_round_key(&mut rk, r);
        add_round_key(&mut s, &rk);
        r += 1;
    }
    s
}

// ---------------------------------------------------------------------------
// IEEE 802.11 CCMP (AES-128-CCM, 8-byte header, 8-byte MIC, fixed buffers)
// ---------------------------------------------------------------------------

fn ccmp_nonce(hdr24: &[u8; 24], pn: u64) -> [u8; 13] {
    let mut nonce = [0u8; 13];
    nonce[0] = 0; // priority
    nonce[1..7].copy_from_slice(&hdr24[10..16]); // A2
    nonce[7] = ((pn >> 40) & 0xFF) as u8;
    nonce[8] = ((pn >> 32) & 0xFF) as u8;
    nonce[9] = ((pn >> 24) & 0xFF) as u8;
    nonce[10] = ((pn >> 16) & 0xFF) as u8;
    nonce[11] = ((pn >> 8) & 0xFF) as u8;
    nonce[12] = (pn & 0xFF) as u8;
    nonce
}

fn ccmp_aad(hdr24: &[u8; 24]) -> [u8; 22] {
    let mut aad = [0u8; 22];
    aad[0] = hdr24[0] & 0x8F;
    aad[1] = (hdr24[1] & 0xC7) | 0x40; // Protected bit is always 1 in AAD
    aad[2..8].copy_from_slice(&hdr24[4..10]); // A1
    aad[8..14].copy_from_slice(&hdr24[10..16]); // A2
    aad[14..20].copy_from_slice(&hdr24[16..22]); // A3
    aad[20] = hdr24[22] & 0x0F; // seq low masked to frag
    aad[21] = 0;
    aad
}

fn ccmp_cbc_mac(tk: &[u8; 16], nonce: &[u8; 13], aad: &[u8; 22], plaintext: &[u8]) -> [u8; 8] {
    let plen = plaintext.len();
    let mut b0 = [0u8; 16];
    b0[0] = 0x59; // Adata=1, M'=3 (8B MIC), L'=1 (2B len)
    b0[1..14].copy_from_slice(nonce);
    b0[14] = ((plen >> 8) & 0xFF) as u8;
    b0[15] = (plen & 0xFF) as u8;
    let mut x = aes128_encrypt_block(tk, &b0);

    let mut aad_blk = [0u8; 32];
    aad_blk[0..2].copy_from_slice(&(aad.len() as u16).to_be_bytes());
    aad_blk[2..24].copy_from_slice(aad);
    let mut off = 0;
    while off < 32 {
        let mut i = 0;
        while i < 16 {
            x[i] ^= aad_blk[off + i];
            i += 1;
        }
        x = aes128_encrypt_block(tk, &x);
        off += 16;
    }

    for chunk in plaintext.chunks(16) {
        let mut i = 0;
        while i < chunk.len() {
            x[i] ^= chunk[i];
            i += 1;
        }
        x = aes128_encrypt_block(tk, &x);
    }
    let mut tag = [0u8; 8];
    tag.copy_from_slice(&x[..8]);
    tag
}

fn ccmp_ctr_block(tk: &[u8; 16], nonce: &[u8; 13], counter: u16) -> [u8; 16] {
    let mut a = [0u8; 16];
    a[0] = 0x01; // L' = L - 1 = 1
    a[1..14].copy_from_slice(nonce);
    a[14..16].copy_from_slice(&counter.to_be_bytes());
    aes128_encrypt_block(tk, &a)
}

/// Encrypts `plaintext` with IEEE 802.11 CCMP into `out` (`8 + plaintext.len() + 8` bytes).
pub fn ccmp_encrypt(
    tk: &[u8; 16],
    hdr24: &[u8; 24],
    pn: u64,
    plaintext: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    let total = 8usize.checked_add(plaintext.len())?.checked_add(8)?;
    if out.len() < total {
        return None;
    }
    let nonce = ccmp_nonce(hdr24, pn);
    let aad = ccmp_aad(hdr24);
    let tag = ccmp_cbc_mac(tk, &nonce, &aad, plaintext);
    let s0 = ccmp_ctr_block(tk, &nonce, 0);

    // 8-byte CCMP header: [pn0, pn1, 0, 0x20 (ExtIV), pn2, pn3, pn4, pn5]
    out[0] = (pn & 0xFF) as u8;
    out[1] = ((pn >> 8) & 0xFF) as u8;
    out[2] = 0;
    out[3] = 0x20;
    out[4] = ((pn >> 16) & 0xFF) as u8;
    out[5] = ((pn >> 24) & 0xFF) as u8;
    out[6] = ((pn >> 32) & 0xFF) as u8;
    out[7] = ((pn >> 40) & 0xFF) as u8;

    let mut pos = 8;
    let mut blk_idx = 0usize;
    for chunk in plaintext.chunks(16) {
        let s = ccmp_ctr_block(tk, &nonce, (blk_idx + 1) as u16);
        let mut i = 0;
        while i < chunk.len() {
            out[pos + i] = chunk[i] ^ s[i];
            i += 1;
        }
        pos += chunk.len();
        blk_idx += 1;
    }
    let mut i = 0;
    while i < 8 {
        out[pos + i] = tag[i] ^ s0[i];
        i += 1;
    }
    Some(total)
}

/// Decrypts an IEEE 802.11 CCMP payload into `out`, returning `(pn, plaintext_len)`.
pub fn ccmp_decrypt(
    tk: &[u8; 16],
    hdr24: &[u8; 24],
    ccmp_payload: &[u8],
    out: &mut [u8],
) -> Option<(u64, usize)> {
    if ccmp_payload.len() < 16 || (ccmp_payload[3] & 0x20) == 0 {
        return None;
    }
    let pn = (ccmp_payload[0] as u64)
        | ((ccmp_payload[1] as u64) << 8)
        | ((ccmp_payload[4] as u64) << 16)
        | ((ccmp_payload[5] as u64) << 24)
        | ((ccmp_payload[6] as u64) << 32)
        | ((ccmp_payload[7] as u64) << 40);
    let ct_len = ccmp_payload.len() - 16;
    if out.len() < ct_len {
        return None;
    }
    let ciphertext = &ccmp_payload[8..8 + ct_len];
    let rx_mic = &ccmp_payload[8 + ct_len..];

    let nonce = ccmp_nonce(hdr24, pn);
    let aad = ccmp_aad(hdr24);
    let mut pos = 0;
    let mut blk_idx = 0usize;
    for chunk in ciphertext.chunks(16) {
        let s = ccmp_ctr_block(tk, &nonce, (blk_idx + 1) as u16);
        let mut i = 0;
        while i < chunk.len() {
            out[pos + i] = chunk[i] ^ s[i];
            i += 1;
        }
        pos += chunk.len();
        blk_idx += 1;
    }
    let tag = ccmp_cbc_mac(tk, &nonce, &aad, &out[..ct_len]);
    let s0 = ccmp_ctr_block(tk, &nonce, 0);
    let mut diff = 0u8;
    let mut i = 0;
    while i < 8 {
        diff |= (tag[i] ^ s0[i]) ^ rx_mic[i];
        i += 1;
    }
    if diff != 0 {
        return None;
    }
    Some((pn, ct_len))
}

// ---------------------------------------------------------------------------
// EAPOL-Key (EtherType 0x888E) parse / build / MIC helpers (zero-alloc)
// ---------------------------------------------------------------------------

pub fn parse_eapol_key(payload: &[u8]) -> Option<EapolKeyHeader> {
    if payload.len() < 99 {
        return None;
    }
    let version = payload[0];
    if (version != 1 && version != 2) || payload[1] != 3 || payload[4] != 2 {
        return None;
    }
    let body_len = u16::from_be_bytes([payload[2], payload[3]]) as usize;
    let total_len = 4usize.checked_add(body_len)?;
    if body_len < 95 || payload.len() < total_len {
        return None;
    }
    let b = &payload[4..total_len];
    let key_info = u16::from_be_bytes([b[1], b[2]]);
    let key_length = u16::from_be_bytes([b[3], b[4]]);
    let replay_counter = u64::from_be_bytes([b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12]]);
    let mut nonce = [0u8; 32];
    nonce.copy_from_slice(&b[13..45]);
    let mut key_iv = [0u8; 16];
    key_iv.copy_from_slice(&b[45..61]);
    let mut key_rsc = [0u8; 8];
    key_rsc.copy_from_slice(&b[61..69]);
    let mut key_id = [0u8; 8];
    key_id.copy_from_slice(&b[69..77]);
    let mut mic = [0u8; 16];
    mic.copy_from_slice(&b[77..93]);
    let key_data_len = u16::from_be_bytes([b[93], b[94]]);
    if 95usize.checked_add(key_data_len as usize)? > body_len {
        return None;
    }
    Some(EapolKeyHeader {
        version,
        key_info,
        key_length,
        replay_counter,
        nonce,
        key_iv,
        key_rsc,
        key_id,
        mic,
        key_data_len,
        total_len,
    })
}

/// Computes HMAC-SHA1-128 MIC over `eapol_frame` with bytes `81..97` treated as zero.
pub fn compute_eapol_mic(kck: &[u8; 16], eapol_frame: &[u8]) -> Option<[u8; 16]> {
    if eapol_frame.len() < 99 {
        return None;
    }
    let body_len = u16::from_be_bytes([eapol_frame[2], eapol_frame[3]]) as usize;
    let total = 4usize.checked_add(body_len)?;
    if body_len < 95 || eapol_frame.len() < total {
        return None;
    }
    let mid = HmacMidstate::new(kck);
    let mut inner = mid.inner;
    inner.update(&eapol_frame[..81]);
    inner.update_zeros(16);
    inner.update(&eapol_frame[97..total]);
    let inner_hash = inner.finalize();
    let mut outer = mid.outer;
    outer.update(&inner_hash);
    let mac = outer.finalize();
    let mut mic = [0u8; 16];
    mic.copy_from_slice(&mac[..16]);
    Some(mic)
}

pub fn verify_eapol_mic(kck: &[u8; 16], eapol_frame: &[u8]) -> bool {
    let Some(expected) = compute_eapol_mic(kck, eapol_frame) else {
        return false;
    };
    let rx = &eapol_frame[81..97];
    let mut diff = 0u8;
    let mut i = 0;
    while i < 16 {
        diff |= expected[i] ^ rx[i];
        i += 1;
    }
    diff == 0
}

fn build_eapol_raw(
    key_info: u16,
    replay_counter: u64,
    nonce: &[u8; 32],
    key_data: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    let body_len = 95usize.checked_add(key_data.len())?;
    let total = 4usize.checked_add(body_len)?;
    if out.len() < total {
        return None;
    }
    out[..total].fill(0);
    out[0] = 0x02; // EAPOL v2
    out[1] = 0x03; // Type: Key
    out[2..4].copy_from_slice(&(body_len as u16).to_be_bytes());
    out[4] = 0x02; // Descriptor type: RSN
    out[5..7].copy_from_slice(&key_info.to_be_bytes());
    out[7..9].copy_from_slice(&16u16.to_be_bytes()); // key_length: CCMP-128
    out[9..17].copy_from_slice(&replay_counter.to_be_bytes());
    out[17..49].copy_from_slice(nonce);
    // key_iv (49..65), key_rsc (65..73), key_id (73..81), mic (81..97) are zeroed
    out[97..99].copy_from_slice(&(key_data.len() as u16).to_be_bytes());
    out[99..total].copy_from_slice(key_data);
    Some(total)
}

pub fn build_eapol_m2(
    kck: &[u8; 16],
    snonce: &[u8; 32],
    replay_counter: u64,
    rsn_ie_tlv: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    let info = KEY_INFO_DESC_VER_HMAC_SHA1_AES | KEY_INFO_TYPE_PAIRWISE | KEY_INFO_MIC;
    let total = build_eapol_raw(info, replay_counter, snonce, rsn_ie_tlv, out)?;
    let mic = compute_eapol_mic(kck, &out[..total])?;
    out[81..97].copy_from_slice(&mic);
    Some(total)
}

pub fn build_eapol_m4(kck: &[u8; 16], replay_counter: u64, out: &mut [u8]) -> Option<usize> {
    let info =
        KEY_INFO_DESC_VER_HMAC_SHA1_AES | KEY_INFO_TYPE_PAIRWISE | KEY_INFO_MIC | KEY_INFO_SECURE;
    let total = build_eapol_raw(info, replay_counter, &[0u8; 32], &[], out)?;
    let mic = compute_eapol_mic(kck, &out[..total])?;
    out[81..97].copy_from_slice(&mic);
    Some(total)
}
