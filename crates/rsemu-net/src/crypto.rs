//! Pure-Rust WPA2-PSK cryptographic primitives (SHA-1, HMAC, PBKDF2, PRF, AES-128, CCMP).
//!
//! Zero unsafe code, zero external dependencies, WASM-safe.

pub use crate::eapol::*;

pub const PBKDF2_DEFAULT_ITERATIONS: u32 = 4096;

/// Pairwise Transient Key (IEEE 802.11i PRF-384).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ptk {
    pub kck: [u8; 16],
    pub kek: [u8; 16],
    pub tk: [u8; 16],
}

// ---------------------------------------------------------------------------
// SHA-1 (FIPS 180-4)
// ---------------------------------------------------------------------------

pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in padded.as_chunks::<64>().0 {
        for (i, slot) in w.iter_mut().take(16).enumerate() {
            let o = i * 4;
            *slot = u32::from_be_bytes([chunk[o], chunk[o + 1], chunk[o + 2], chunk[o + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (i, &word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

// ---------------------------------------------------------------------------
// HMAC-SHA1 (RFC 2104), PBKDF2-HMAC-SHA1 (RFC 2898), IEEE 802.11i PRF-384
// ---------------------------------------------------------------------------

pub fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..20].copy_from_slice(&sha1(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    let mut outer = [0u8; 84];
    for i in 0..64 {
        inner.push(k[i] ^ 0x36);
        outer[i] = k[i] ^ 0x5C;
    }
    inner.extend_from_slice(msg);
    let inner_hash = sha1(&inner);
    outer[64..84].copy_from_slice(&inner_hash);
    sha1(&outer)
}

pub fn pbkdf2_hmac_sha1(passphrase: &[u8], ssid: &[u8], iterations: u32) -> [u8; 32] {
    let iters = iterations.max(1);
    let mut dk = [0u8; 32];
    for block_idx in 1u32..=2 {
        let mut salt_blk = Vec::with_capacity(ssid.len() + 4);
        salt_blk.extend_from_slice(ssid);
        salt_blk.extend_from_slice(&block_idx.to_be_bytes());
        let mut u = hmac_sha1(passphrase, &salt_blk);
        let mut t = u;
        for _ in 1..iters {
            u = hmac_sha1(passphrase, &u);
            for (ti, &ui) in t.iter_mut().zip(u.iter()) {
                *ti ^= ui;
            }
        }
        if block_idx == 1 {
            dk[..20].copy_from_slice(&t);
        } else {
            dk[20..32].copy_from_slice(&t[..12]);
        }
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
    let mut buf = Vec::with_capacity(LABEL.len() + 77);
    buf.extend_from_slice(LABEL);
    buf.extend_from_slice(mac_lo);
    buf.extend_from_slice(mac_hi);
    buf.extend_from_slice(n_lo);
    buf.extend_from_slice(n_hi);
    buf.push(0);
    let idx_pos = buf.len() - 1;

    let mut raw = [0u8; 60];
    for i in 0..3u8 {
        buf[idx_pos] = i;
        let h = hmac_sha1(pmk, &buf);
        raw[(i as usize) * 20..(i as usize + 1) * 20].copy_from_slice(&h);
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
// FIPS-197 AES-128 & RFC 3394 Key Wrap / Unwrap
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

const INV_SBOX: [u8; 256] = {
    let mut inv = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        inv[SBOX[i] as usize] = i as u8;
        i += 1;
    }
    inv
};

const RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1B, 0x36];

#[inline]
fn xtime(x: u8) -> u8 {
    (x << 1) ^ (((x >> 7) & 1) * 0x1B)
}

#[inline]
fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        a = xtime(a);
        b >>= 1;
    }
    p
}

fn aes128_expand_key(key: &[u8; 16]) -> [[u8; 16]; 11] {
    let mut rk = [[0u8; 16]; 11];
    rk[0] = *key;
    for r in 1..=10 {
        let prev = rk[r - 1];
        let mut cur = [0u8; 16];
        cur[0] = prev[0] ^ SBOX[prev[13] as usize] ^ RCON[r - 1];
        cur[1] = prev[1] ^ SBOX[prev[14] as usize];
        cur[2] = prev[2] ^ SBOX[prev[15] as usize];
        cur[3] = prev[3] ^ SBOX[prev[12] as usize];
        for i in 4..16 {
            cur[i] = prev[i] ^ cur[i - 4];
        }
        rk[r] = cur;
    }
    rk
}

#[inline]
fn add_round_key(state: &mut [u8; 16], rk: &[u8; 16]) {
    for (s, k) in state.iter_mut().zip(rk.iter()) {
        *s ^= *k;
    }
}

pub fn aes128_encrypt_block(key: &[u8; 16], block: &[u8; 16]) -> [u8; 16] {
    let rk = aes128_expand_key(key);
    let mut s = *block;
    add_round_key(&mut s, &rk[0]);
    for (r, round_key) in rk.iter().enumerate().skip(1) {
        for b in &mut s {
            *b = SBOX[*b as usize];
        }
        // ShiftRows
        s = [
            s[0], s[5], s[10], s[15], s[4], s[9], s[14], s[3], s[8], s[13], s[2], s[7], s[12],
            s[1], s[6], s[11],
        ];
        if r < 10 {
            for col in s.as_chunks_mut::<4>().0 {
                let [a0, a1, a2, a3] = *col;
                let t = a0 ^ a1 ^ a2 ^ a3;
                col[0] = a0 ^ t ^ xtime(a0 ^ a1);
                col[1] = a1 ^ t ^ xtime(a1 ^ a2);
                col[2] = a2 ^ t ^ xtime(a2 ^ a3);
                col[3] = a3 ^ t ^ xtime(a3 ^ a0);
            }
        }
        add_round_key(&mut s, round_key);
    }
    s
}

pub fn aes128_decrypt_block(key: &[u8; 16], block: &[u8; 16]) -> [u8; 16] {
    let rk = aes128_expand_key(key);
    let mut s = *block;
    add_round_key(&mut s, &rk[10]);
    for r in (0..10).rev() {
        // InvShiftRows
        s = [
            s[0], s[13], s[10], s[7], s[4], s[1], s[14], s[11], s[8], s[5], s[2], s[15], s[12],
            s[9], s[6], s[3],
        ];
        for b in &mut s {
            *b = INV_SBOX[*b as usize];
        }
        add_round_key(&mut s, &rk[r]);
        if r > 0 {
            for col in s.as_chunks_mut::<4>().0 {
                let [a0, a1, a2, a3] = *col;
                col[0] = gf_mul(a0, 14) ^ gf_mul(a1, 11) ^ gf_mul(a2, 13) ^ gf_mul(a3, 9);
                col[1] = gf_mul(a0, 9) ^ gf_mul(a1, 14) ^ gf_mul(a2, 11) ^ gf_mul(a3, 13);
                col[2] = gf_mul(a0, 13) ^ gf_mul(a1, 9) ^ gf_mul(a2, 14) ^ gf_mul(a3, 11);
                col[3] = gf_mul(a0, 11) ^ gf_mul(a1, 13) ^ gf_mul(a2, 9) ^ gf_mul(a3, 14);
            }
        }
    }
    s
}

const KEY_WRAP_IV: [u8; 8] = [0xA6; 8];

/// RFC 3394 AES-128 Key Wrap. Zero-pads `plaintext` to a multiple of 8 bytes (>= 16) if needed.
pub fn aes_key_wrap(kek: &[u8; 16], plaintext: &[u8]) -> Vec<u8> {
    let mut pt = plaintext.to_vec();
    while pt.len() < 16 || !pt.len().is_multiple_of(8) {
        pt.push(0);
    }
    let n = pt.len() / 8;
    let mut a = KEY_WRAP_IV;
    let mut r: Vec<[u8; 8]> = pt.as_chunks::<8>().0.to_vec();
    for j in 0..6usize {
        for (i, ri) in r.iter_mut().enumerate() {
            let mut blk = [0u8; 16];
            blk[..8].copy_from_slice(&a);
            blk[8..].copy_from_slice(ri);
            let enc = aes128_encrypt_block(kek, &blk);
            let t = ((n * j) + i + 1) as u64;
            let tb = t.to_be_bytes();
            for k in 0..8 {
                a[k] = enc[k] ^ tb[k];
            }
            ri.copy_from_slice(&enc[8..16]);
        }
    }
    let mut out = Vec::with_capacity(8 + pt.len());
    out.extend_from_slice(&a);
    for ri in r {
        out.extend_from_slice(&ri);
    }
    out
}

/// RFC 3394 AES-128 Key Unwrap. Returns `None` if integrity check (IV `0xA6..A6`) fails.
pub fn aes_key_unwrap(kek: &[u8; 16], ciphertext: &[u8]) -> Option<Vec<u8>> {
    if ciphertext.len() < 24 || !ciphertext.len().is_multiple_of(8) {
        return None;
    }
    let n = (ciphertext.len() / 8) - 1;
    let mut a = [0u8; 8];
    a.copy_from_slice(&ciphertext[..8]);
    let mut r: Vec<[u8; 8]> = ciphertext[8..].as_chunks::<8>().0.to_vec();
    for j in (0..6usize).rev() {
        for i in (0..n).rev() {
            let t = ((n * j) + i + 1) as u64;
            let tb = t.to_be_bytes();
            let mut blk = [0u8; 16];
            for k in 0..8 {
                blk[k] = a[k] ^ tb[k];
            }
            blk[8..].copy_from_slice(&r[i]);
            let dec = aes128_decrypt_block(kek, &blk);
            a.copy_from_slice(&dec[..8]);
            r[i].copy_from_slice(&dec[8..16]);
        }
    }
    if a != KEY_WRAP_IV {
        return None;
    }
    let mut out = Vec::with_capacity(n * 8);
    for ri in r {
        out.extend_from_slice(&ri);
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// IEEE 802.11 CCMP (AES-128-CCM, 8-byte header, 8-byte MIC)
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
    for chunk in aad_blk.as_chunks::<16>().0 {
        for (xi, &ci) in x.iter_mut().zip(chunk.iter()) {
            *xi ^= ci;
        }
        x = aes128_encrypt_block(tk, &x);
    }

    for chunk in plaintext.chunks(16) {
        for (xi, &ci) in x.iter_mut().zip(chunk.iter()) {
            *xi ^= ci;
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

pub fn ccmp_encrypt(tk: &[u8; 16], hdr24: &[u8; 24], pn: u64, plaintext: &[u8]) -> Vec<u8> {
    let nonce = ccmp_nonce(hdr24, pn);
    let aad = ccmp_aad(hdr24);
    let tag = ccmp_cbc_mac(tk, &nonce, &aad, plaintext);
    let s0 = ccmp_ctr_block(tk, &nonce, 0);

    let mut out = Vec::with_capacity(8 + plaintext.len() + 8);
    // 8-byte CCMP header: [pn0, pn1, 0, 0x20 (ExtIV), pn2, pn3, pn4, pn5]
    out.push((pn & 0xFF) as u8);
    out.push(((pn >> 8) & 0xFF) as u8);
    out.push(0);
    out.push(0x20);
    out.push(((pn >> 16) & 0xFF) as u8);
    out.push(((pn >> 24) & 0xFF) as u8);
    out.push(((pn >> 32) & 0xFF) as u8);
    out.push(((pn >> 40) & 0xFF) as u8);

    for (blk_idx, chunk) in plaintext.chunks(16).enumerate() {
        let s = ccmp_ctr_block(tk, &nonce, (blk_idx + 1) as u16);
        for (&p, &k) in chunk.iter().zip(s.iter()) {
            out.push(p ^ k);
        }
    }
    for i in 0..8 {
        out.push(tag[i] ^ s0[i]);
    }
    out
}

pub fn ccmp_decrypt(
    tk: &[u8; 16],
    hdr24: &[u8; 24],
    ccmp_payload: &[u8],
) -> Option<(u64, Vec<u8>)> {
    if ccmp_payload.len() < 16 || (ccmp_payload[3] & 0x20) == 0 {
        return None;
    }
    let pn = (ccmp_payload[0] as u64)
        | ((ccmp_payload[1] as u64) << 8)
        | ((ccmp_payload[4] as u64) << 16)
        | ((ccmp_payload[5] as u64) << 24)
        | ((ccmp_payload[6] as u64) << 32)
        | ((ccmp_payload[7] as u64) << 40);
    let ct_end = ccmp_payload.len() - 8;
    let ciphertext = &ccmp_payload[8..ct_end];
    let rx_mic = &ccmp_payload[ct_end..];

    let nonce = ccmp_nonce(hdr24, pn);
    let aad = ccmp_aad(hdr24);
    let mut plaintext = Vec::with_capacity(ciphertext.len());
    for (blk_idx, chunk) in ciphertext.chunks(16).enumerate() {
        let s = ccmp_ctr_block(tk, &nonce, (blk_idx + 1) as u16);
        for (&c, &k) in chunk.iter().zip(s.iter()) {
            plaintext.push(c ^ k);
        }
    }
    let tag = ccmp_cbc_mac(tk, &nonce, &aad, &plaintext);
    let s0 = ccmp_ctr_block(tk, &nonce, 0);
    let mut diff = 0u8;
    for i in 0..8 {
        diff |= (tag[i] ^ s0[i]) ^ rx_mic[i];
    }
    if diff != 0 {
        return None;
    }
    Some((pn, plaintext))
}
