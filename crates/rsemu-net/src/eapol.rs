//! EAPOL-Key (EtherType `0x888E`) framing, RSN IE constants, and MIC helpers.

use crate::crypto::{Ptk, aes_key_wrap, hmac_sha1};

pub const ETHERTYPE_EAPOL: u16 = 0x888E;

pub const KEY_INFO_DESC_VER_HMAC_SHA1_AES: u16 = 2;
pub const KEY_INFO_TYPE_PAIRWISE: u16 = 1 << 3;
pub const KEY_INFO_INSTALL: u16 = 1 << 6;
pub const KEY_INFO_ACK: u16 = 1 << 7;
pub const KEY_INFO_MIC: u16 = 1 << 8;
pub const KEY_INFO_SECURE: u16 = 1 << 9;
pub const KEY_INFO_ERROR: u16 = 1 << 10;
pub const KEY_INFO_REQUEST: u16 = 1 << 11;
pub const KEY_INFO_ENC_KEY_DATA: u16 = 1 << 12;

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

/// Parsed EAPOL-Key (RSN descriptor type 2) frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EapolKeyFrame {
    pub version: u8,
    pub key_info: u16,
    pub key_length: u16,
    pub replay_counter: u64,
    pub nonce: [u8; 32],
    pub key_iv: [u8; 16],
    pub key_rsc: [u8; 8],
    pub key_id: [u8; 8],
    pub mic: [u8; 16],
    pub key_data: Vec<u8>,
}

pub fn build_gtk_kde(gtk_id: u8, gtk: &[u8; 16]) -> Vec<u8> {
    let mut kde = Vec::with_capacity(24);
    kde.extend_from_slice(&[0xDD, 22, 0x00, 0x0F, 0xAC, 0x01, gtk_id & 0x03, 0x00]);
    kde.extend_from_slice(gtk);
    kde
}

fn build_eapol_raw(
    key_info: u16,
    replay_counter: u64,
    nonce: &[u8; 32],
    key_data: &[u8],
) -> Vec<u8> {
    let body_len = (95 + key_data.len()) as u16;
    let mut out = Vec::with_capacity(4 + body_len as usize);
    out.push(0x02); // EAPOL v2
    out.push(0x03); // Type: Key
    out.extend_from_slice(&body_len.to_be_bytes());
    out.push(0x02); // Descriptor type: RSN
    out.extend_from_slice(&key_info.to_be_bytes());
    out.extend_from_slice(&16u16.to_be_bytes()); // key_length: CCMP-128
    out.extend_from_slice(&replay_counter.to_be_bytes());
    out.extend_from_slice(nonce);
    out.extend_from_slice(&[0u8; 16]); // key_iv
    out.extend_from_slice(&[0u8; 8]); // key_rsc
    out.extend_from_slice(&[0u8; 8]); // key_id
    out.extend_from_slice(&[0u8; 16]); // MIC placeholder (bytes 81..97)
    out.extend_from_slice(&(key_data.len() as u16).to_be_bytes());
    out.extend_from_slice(key_data);
    out
}

pub fn parse_eapol_key(payload: &[u8]) -> Option<EapolKeyFrame> {
    if payload.len() < 99 {
        return None;
    }
    let version = payload[0];
    if (version != 1 && version != 2) || payload[1] != 3 || payload[4] != 2 {
        return None;
    }
    let body_len = u16::from_be_bytes([payload[2], payload[3]]) as usize;
    if body_len < 95 || payload.len() < 4 + body_len {
        return None;
    }
    let b = &payload[4..4 + body_len];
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
    let kd_len = u16::from_be_bytes([b[93], b[94]]) as usize;
    let key_data = b.get(95..95 + kd_len)?.to_vec();
    Some(EapolKeyFrame {
        version,
        key_info,
        key_length,
        replay_counter,
        nonce,
        key_iv,
        key_rsc,
        key_id,
        mic,
        key_data,
    })
}

pub fn compute_eapol_mic(kck: &[u8; 16], eapol_frame: &[u8]) -> Option<[u8; 16]> {
    if eapol_frame.len() < 99 {
        return None;
    }
    let body_len = u16::from_be_bytes([eapol_frame[2], eapol_frame[3]]) as usize;
    let total = 4 + body_len;
    if body_len < 95 || eapol_frame.len() < total {
        return None;
    }
    let mut copy = eapol_frame[..total].to_vec();
    copy[81..97].fill(0);
    let mac = hmac_sha1(kck, &copy);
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
    for i in 0..16 {
        diff |= expected[i] ^ rx[i];
    }
    diff == 0
}

fn sign_eapol(kck: &[u8; 16], mut frame: Vec<u8>) -> Vec<u8> {
    if let Some(mic) = compute_eapol_mic(kck, &frame) {
        frame[81..97].copy_from_slice(&mic);
    }
    frame
}

pub fn build_eapol_m1(anonce: &[u8; 32], replay_counter: u64) -> Vec<u8> {
    let info = KEY_INFO_DESC_VER_HMAC_SHA1_AES | KEY_INFO_TYPE_PAIRWISE | KEY_INFO_ACK;
    build_eapol_raw(info, replay_counter, anonce, &[])
}

pub fn build_eapol_m2(
    kck: &[u8; 16],
    snonce: &[u8; 32],
    replay_counter: u64,
    rsn_ie_tlv: &[u8],
) -> Vec<u8> {
    let info = KEY_INFO_DESC_VER_HMAC_SHA1_AES | KEY_INFO_TYPE_PAIRWISE | KEY_INFO_MIC;
    sign_eapol(
        kck,
        build_eapol_raw(info, replay_counter, snonce, rsn_ie_tlv),
    )
}

pub fn build_eapol_m3(
    ptk: &Ptk,
    anonce: &[u8; 32],
    replay_counter: u64,
    gtk: &[u8; 16],
    gtk_id: u8,
    rsn_ie_tlv: &[u8],
) -> Vec<u8> {
    let mut kd = Vec::with_capacity(rsn_ie_tlv.len() + 32);
    kd.extend_from_slice(rsn_ie_tlv);
    kd.extend_from_slice(&build_gtk_kde(gtk_id, gtk));
    if !kd.len().is_multiple_of(8) {
        kd.push(0xDD);
        while !kd.len().is_multiple_of(8) {
            kd.push(0x00);
        }
    }
    let wrapped = aes_key_wrap(&ptk.kek, &kd);
    let info = KEY_INFO_DESC_VER_HMAC_SHA1_AES
        | KEY_INFO_TYPE_PAIRWISE
        | KEY_INFO_INSTALL
        | KEY_INFO_ACK
        | KEY_INFO_MIC
        | KEY_INFO_SECURE
        | KEY_INFO_ENC_KEY_DATA;
    sign_eapol(
        &ptk.kck,
        build_eapol_raw(info, replay_counter, anonce, &wrapped),
    )
}

pub fn build_eapol_m4(kck: &[u8; 16], replay_counter: u64) -> Vec<u8> {
    let info =
        KEY_INFO_DESC_VER_HMAC_SHA1_AES | KEY_INFO_TYPE_PAIRWISE | KEY_INFO_MIC | KEY_INFO_SECURE;
    sign_eapol(kck, build_eapol_raw(info, replay_counter, &[0u8; 32], &[]))
}
