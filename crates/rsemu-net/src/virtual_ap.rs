//! Virtual 802.11 Access Point supporting multi-AP profiles, WPA2-PSK 4-way handshake, and CCMP.

use std::collections::VecDeque;

use rsemu_core::{SimTimePs, WifiRxFrame};

use crate::crypto::{
    self, ETHERTYPE_EAPOL, KEY_INFO_ACK, KEY_INFO_MIC, KEY_INFO_SECURE, PBKDF2_DEFAULT_ITERATIONS,
    Ptk, RSN_IE_WPA2_CCMP_TLV,
};
use crate::ieee80211::{
    self, BROADCAST_MAC, ETH_HDR_LEN, ParsedMgmtFrame, build_assoc_resp, build_auth,
    build_beacon_rsn, build_deauth, build_probe_resp_rsn, ethernet_to_from_ds,
    ethernet_to_from_ds_ccmp,
};
use crate::telemetry::{ApProfile, WifiSecurity};

/// 100 TU = 102.4 ms in picoseconds.
pub const BEACON_INTERVAL_PS: SimTimePs = 102_400_000_000;
const DEAUTH_REASON_4WAY_FAILED: u16 = 15;
const DEAUTH_REASON_DISASSOC: u16 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HandshakeStage {
    WaitingM2,
    WaitingM4,
    Complete,
}

struct ApHandshake {
    sta_mac: [u8; 6],
    anonce: [u8; 32],
    gtk: [u8; 16],
    replay_counter: u64,
    ptk: Option<Ptk>,
    stage: HandshakeStage,
}

struct ApSlot {
    profile: ApProfile,
    next_beacon_ps: Option<SimTimePs>,
}

/// Simulated multi-SSID 802.11 Access Point with optional WPA2-PSK/CCMP security.
pub struct VirtualAp {
    aps: Vec<ApSlot>,
    authenticated_sta: Option<[u8; 6]>,
    associated_sta: Option<[u8; 6]>,
    associated_ap_idx: Option<usize>,
    handshake: Option<ApHandshake>,
    wpa2_authenticated: bool,
    tx_pn: u64,
    nonce_counter: u64,
    seq_num: u16,
    rx_queue: VecDeque<WifiRxFrame>,
}

impl VirtualAp {
    pub fn new(profiles: Vec<ApProfile>) -> Self {
        Self {
            aps: profiles
                .into_iter()
                .map(|profile| ApSlot {
                    profile,
                    next_beacon_ps: None,
                })
                .collect(),
            authenticated_sta: None,
            associated_sta: None,
            associated_ap_idx: None,
            handshake: None,
            wpa2_authenticated: false,
            tx_pn: 1,
            nonce_counter: 1,
            seq_num: 1,
            rx_queue: VecDeque::new(),
        }
    }

    pub fn is_associated(&self) -> bool {
        self.associated_sta.is_some()
    }

    pub fn is_wpa2_authenticated(&self) -> bool {
        self.wpa2_authenticated
    }

    pub fn active_aps(&self) -> Vec<ApProfile> {
        self.aps
            .iter()
            .filter(|a| a.profile.enabled)
            .map(|a| a.profile.clone())
            .collect()
    }

    pub fn connected_ssid(&self) -> Option<String> {
        self.associated_ap_idx
            .and_then(|idx| self.aps.get(idx))
            .map(|a| a.profile.ssid.clone())
    }

    pub fn connected_security(&self) -> WifiSecurity {
        self.associated_ap_idx
            .and_then(|idx| self.aps.get(idx))
            .map(|a| a.profile.security)
            .or_else(|| {
                self.aps
                    .iter()
                    .find(|a| a.profile.enabled)
                    .map(|a| a.profile.security)
            })
            .unwrap_or(WifiSecurity::Open)
    }

    fn next_seq(&mut self) -> u16 {
        let s = self.seq_num;
        self.seq_num = self.seq_num.wrapping_add(1) & 0x0FFF;
        s
    }

    fn gen_nonce32(&mut self, tag: u8, bssid: [u8; 6], now_ps: SimTimePs) -> [u8; 32] {
        let ctr = self.nonce_counter;
        self.nonce_counter = self.nonce_counter.wrapping_add(1);
        let mut seed = Vec::with_capacity(24);
        seed.push(tag);
        seed.extend_from_slice(&bssid);
        seed.extend_from_slice(&ctr.to_le_bytes());
        seed.extend_from_slice(&now_ps.to_le_bytes());
        let h1 = crypto::sha1(&seed);
        seed[0] = tag.wrapping_add(1);
        let h2 = crypto::sha1(&seed);
        let mut out = [0u8; 32];
        out[..20].copy_from_slice(&h1);
        out[20..32].copy_from_slice(&h2[..12]);
        out
    }

    fn push_rx(&mut self, channel: u8, rssi: i8, data: Vec<u8>) {
        self.rx_queue.push_back(WifiRxFrame {
            data,
            rssi,
            channel,
        });
    }

    fn wrap_eapol_from_ds(
        &mut self,
        bssid: [u8; 6],
        dst: [u8; 6],
        eapol: &[u8],
    ) -> Option<Vec<u8>> {
        let mut eth = Vec::with_capacity(ETH_HDR_LEN + eapol.len());
        eth.extend_from_slice(&dst);
        eth.extend_from_slice(&bssid);
        eth.extend_from_slice(&ETHERTYPE_EAPOL.to_be_bytes());
        eth.extend_from_slice(eapol);
        let seq = self.next_seq();
        ethernet_to_from_ds(&eth, bssid, seq)
    }

    fn clear_assoc(&mut self) {
        self.authenticated_sta = None;
        self.associated_sta = None;
        self.associated_ap_idx = None;
        self.handshake = None;
        self.wpa2_authenticated = false;
        self.tx_pn = 1;
    }

    /// Sends an 802.11 Deauthentication frame to the associated STA and clears state.
    pub fn force_deauth(&mut self) {
        let Some(ap_idx) = self.associated_ap_idx else {
            return;
        };
        let Some(ap) = self.aps.get(ap_idx) else {
            self.clear_assoc();
            return;
        };
        let (bssid, ch, rssi) = (ap.profile.bssid, ap.profile.channel, ap.profile.rssi);
        let dst = self.associated_sta.unwrap_or(BROADCAST_MAC);
        let seq = self.next_seq();
        let deauth = build_deauth(dst, bssid, bssid, DEAUTH_REASON_DISASSOC, seq);
        self.clear_assoc();
        self.push_rx(ch, rssi, deauth);
    }

    /// Emits Beacons for every enabled AP whose TBTT has arrived.
    pub fn poll_beacon(&mut self, now_ps: SimTimePs) {
        for idx in 0..self.aps.len() {
            if !self.aps[idx].profile.enabled {
                continue;
            }
            let due = match self.aps[idx].next_beacon_ps {
                None => {
                    self.aps[idx].next_beacon_ps = Some(now_ps.saturating_add(BEACON_INTERVAL_PS));
                    true
                }
                Some(next) if now_ps >= next => {
                    let mut advanced = next;
                    while advanced <= now_ps {
                        advanced = advanced.saturating_add(BEACON_INTERVAL_PS);
                    }
                    self.aps[idx].next_beacon_ps = Some(advanced);
                    true
                }
                Some(_) => false,
            };
            if due {
                let seq = self.next_seq();
                let ts_us = now_ps / 1_000_000;
                let (bssid, ch, rssi, ssid, wpa2) = {
                    let p = &self.aps[idx].profile;
                    (
                        p.bssid,
                        p.channel,
                        p.rssi,
                        p.ssid.clone(),
                        p.security == WifiSecurity::Wpa2Psk,
                    )
                };
                let frame = build_beacon_rsn(bssid, ts_us, ch, &ssid, seq, wpa2);
                self.push_rx(ch, rssi, frame);
            }
        }
    }

    /// Handles a frame transmitted by the MCU.
    /// Returns decoded Ethernet II bytes if this was an accepted Data frame for the gateway.
    pub fn handle_tx(&mut self, channel: u8, frame: &[u8], now_ps: SimTimePs) -> Option<Vec<u8>> {
        if let Some(mgmt) = ieee80211::parse_mgmt_frame(frame) {
            self.handle_mgmt(channel, mgmt, now_ps);
            return None;
        }
        let hdr = ieee80211::FrameHeader::parse(frame)?;
        if hdr.frame_type != ieee80211::TYPE_DATA || !hdr.to_ds || hdr.from_ds {
            return None;
        }
        let ap_idx = self.aps.iter().position(|a| {
            a.profile.enabled && a.profile.channel == channel && a.profile.bssid == hdr.addr1
        })?;
        let is_wpa2 = self.aps[ap_idx].profile.security == WifiSecurity::Wpa2Psk;

        if !hdr.protected {
            let eth_data = ieee80211::data_to_ethernet(frame)?;
            if eth_data.eth.len() >= ETH_HDR_LEN
                && u16::from_be_bytes([eth_data.eth[12], eth_data.eth[13]]) == ETHERTYPE_EAPOL
            {
                if is_wpa2 {
                    self.handle_eapol_tx(ap_idx, eth_data.src_mac, &eth_data.eth[ETH_HDR_LEN..]);
                }
                return None;
            }
            if is_wpa2 {
                tracing::debug!("dropping unencrypted data frame on WPA2-PSK AP");
                return None;
            }
            if self.associated_sta.is_none() {
                self.associated_sta = Some(eth_data.src_mac);
                self.associated_ap_idx = Some(ap_idx);
            }
            return Some(eth_data.eth);
        }

        // Protected (CCMP) data frame
        if !is_wpa2 || !self.wpa2_authenticated || self.associated_ap_idx != Some(ap_idx) {
            return None;
        }
        let tk = self.handshake.as_ref()?.ptk.as_ref()?.tk;
        let eth_data = ieee80211::data_to_ethernet_ccmp(frame, Some(&tk))?;
        Some(eth_data.eth)
    }

    fn handle_eapol_tx(&mut self, ap_idx: usize, src_mac: [u8; 6], eapol_bytes: &[u8]) {
        let Some(eapol) = crypto::parse_eapol_key(eapol_bytes) else {
            return;
        };
        let (bssid, ch, rssi, ssid, password) = {
            let p = &self.aps[ap_idx].profile;
            (
                p.bssid,
                p.channel,
                p.rssi,
                p.ssid.clone(),
                p.password.clone(),
            )
        };
        let ack = (eapol.key_info & KEY_INFO_ACK) != 0;
        let mic = (eapol.key_info & KEY_INFO_MIC) != 0;
        let secure = (eapol.key_info & KEY_INFO_SECURE) != 0;

        let stage = match self.handshake.as_ref() {
            Some(hs) if hs.sta_mac == src_mac => hs.stage,
            _ => return,
        };

        if stage == HandshakeStage::WaitingM2 && mic && !ack && !secure {
            let anonce = match self.handshake.as_ref() {
                Some(hs) => hs.anonce,
                None => return,
            };
            let pmk = crypto::pbkdf2_hmac_sha1(
                password.as_bytes(),
                ssid.as_bytes(),
                PBKDF2_DEFAULT_ITERATIONS,
            );
            let ptk = crypto::derive_ptk(&pmk, &bssid, &src_mac, &anonce, &eapol.nonce);
            if !crypto::verify_eapol_mic(&ptk.kck, eapol_bytes) {
                tracing::warn!(ssid = %ssid, "WPA2-PSK M2 MIC failed; sending Deauth reason 15");
                let seq = self.next_seq();
                let deauth = build_deauth(src_mac, bssid, bssid, DEAUTH_REASON_4WAY_FAILED, seq);
                self.clear_assoc();
                self.push_rx(ch, rssi, deauth);
                return;
            }
            let gtk = if let Some(hs) = self.handshake.as_mut() {
                hs.ptk = Some(ptk);
                hs.replay_counter = eapol.replay_counter.saturating_add(1);
                hs.stage = HandshakeStage::WaitingM4;
                (hs.gtk, hs.replay_counter)
            } else {
                return;
            };
            let m3 = crypto::build_eapol_m3(&ptk, &anonce, gtk.1, &gtk.0, 1, &RSN_IE_WPA2_CCMP_TLV);
            if let Some(frame) = self.wrap_eapol_from_ds(bssid, src_mac, &m3) {
                self.push_rx(ch, rssi, frame);
                tracing::debug!(ssid = %ssid, "virtual AP sent EAPOL-Key M3");
            }
        } else if stage == HandshakeStage::WaitingM4 && mic && !ack && secure {
            let valid = self
                .handshake
                .as_ref()
                .and_then(|hs| hs.ptk.as_ref())
                .is_some_and(|ptk| crypto::verify_eapol_mic(&ptk.kck, eapol_bytes));
            if !valid {
                tracing::warn!(ssid = %ssid, "WPA2-PSK M4 MIC failed; sending Deauth reason 15");
                let seq = self.next_seq();
                let deauth = build_deauth(src_mac, bssid, bssid, DEAUTH_REASON_4WAY_FAILED, seq);
                self.clear_assoc();
                self.push_rx(ch, rssi, deauth);
                return;
            }
            if let Some(hs) = self.handshake.as_mut() {
                hs.stage = HandshakeStage::Complete;
            }
            self.wpa2_authenticated = true;
            self.tx_pn = 1;
            tracing::info!(ssid = %ssid, "virtual AP completed WPA2-PSK 4-way handshake");
        }
    }

    fn match_ap_idx(&self, channel: u8, bssid: [u8; 6], ssid: Option<&str>) -> Option<usize> {
        self.aps.iter().position(|a| {
            a.profile.enabled
                && a.profile.channel == channel
                && (a.profile.bssid == bssid || bssid == BROADCAST_MAC)
                && ssid.is_none_or(|s| s.is_empty() || s == a.profile.ssid)
        })
    }

    fn handle_mgmt(&mut self, channel: u8, mgmt: ParsedMgmtFrame, now_ps: SimTimePs) {
        match mgmt {
            ParsedMgmtFrame::ProbeReq { src, ssid, .. } => {
                let ts_us = now_ps / 1_000_000;
                let matches: Vec<_> = self
                    .aps
                    .iter()
                    .filter(|a| {
                        a.profile.enabled
                            && a.profile.channel == channel
                            && (ssid.is_empty() || ssid == a.profile.ssid)
                    })
                    .map(|a| {
                        (
                            a.profile.bssid,
                            a.profile.channel,
                            a.profile.rssi,
                            a.profile.ssid.clone(),
                            a.profile.security == WifiSecurity::Wpa2Psk,
                        )
                    })
                    .collect();
                for (bssid, ch, rssi, ap_ssid, wpa2) in matches {
                    let seq = self.next_seq();
                    let resp = build_probe_resp_rsn(src, bssid, ts_us, ch, &ap_ssid, seq, wpa2);
                    self.push_rx(ch, rssi, resp);
                    tracing::debug!(ssid = %ap_ssid, wpa2, "virtual AP answered ProbeReq");
                }
            }
            ParsedMgmtFrame::Auth {
                src,
                bssid,
                alg,
                seq: auth_seq,
                ..
            } if alg == 0 && auth_seq == 1 => {
                if let Some(idx) = self.match_ap_idx(channel, bssid, None) {
                    let (ap_bssid, ch, rssi) = {
                        let p = &self.aps[idx].profile;
                        (p.bssid, p.channel, p.rssi)
                    };
                    self.authenticated_sta = Some(src);
                    let seq = self.next_seq();
                    let resp = build_auth(src, ap_bssid, ap_bssid, 2, 0, seq);
                    self.push_rx(ch, rssi, resp);
                    tracing::debug!("virtual AP answered Open Auth (seq 1 -> 2, status 0)");
                }
            }
            ParsedMgmtFrame::AssocReq {
                src, bssid, ssid, ..
            } => {
                if let Some(idx) = self.match_ap_idx(channel, bssid, Some(&ssid)) {
                    let (ap_bssid, ch, rssi, ap_ssid, wpa2) = {
                        let p = &self.aps[idx].profile;
                        (
                            p.bssid,
                            p.channel,
                            p.rssi,
                            p.ssid.clone(),
                            p.security == WifiSecurity::Wpa2Psk,
                        )
                    };
                    self.clear_assoc();
                    self.authenticated_sta = Some(src);
                    self.associated_sta = Some(src);
                    self.associated_ap_idx = Some(idx);
                    let seq = self.next_seq();
                    let resp = build_assoc_resp(src, ap_bssid, ap_bssid, 0, 1, seq);
                    self.push_rx(ch, rssi, resp);
                    tracing::info!(ssid = %ap_ssid, wpa2, "virtual AP associated STA (AID=1)");
                    if wpa2 {
                        let anonce = self.gen_nonce32(0xA1, ap_bssid, now_ps);
                        let gtk_full = self.gen_nonce32(0xB7, ap_bssid, now_ps);
                        let mut gtk = [0u8; 16];
                        gtk.copy_from_slice(&gtk_full[..16]);
                        self.handshake = Some(ApHandshake {
                            sta_mac: src,
                            anonce,
                            gtk,
                            replay_counter: 1,
                            ptk: None,
                            stage: HandshakeStage::WaitingM2,
                        });
                        let m1 = crypto::build_eapol_m1(&anonce, 1);
                        if let Some(frame) = self.wrap_eapol_from_ds(ap_bssid, src, &m1) {
                            self.push_rx(ch, rssi, frame);
                            tracing::debug!(ssid = %ap_ssid, "virtual AP sent EAPOL-Key M1");
                        }
                    }
                }
            }
            ParsedMgmtFrame::Deauth { src, bssid, .. } => {
                let matched = self
                    .associated_ap_idx
                    .and_then(|i| self.aps.get(i))
                    .is_some_and(|a| a.profile.bssid == bssid || bssid == BROADCAST_MAC);
                if matched
                    && (self.associated_sta == Some(src) || self.authenticated_sta == Some(src))
                {
                    self.clear_assoc();
                    tracing::info!("virtual AP received Deauth; cleared STA association");
                }
            }
            _ => {}
        }
    }

    /// Wraps an Ethernet II frame into an 802.11 FromDS Data frame (CCMP if WPA2-authenticated).
    pub fn enqueue_from_eth(&mut self, eth: &[u8]) {
        let Some(ap_idx) = self.associated_ap_idx else {
            return;
        };
        let (bssid, ch, rssi, wpa2) = {
            let p = &self.aps[ap_idx].profile;
            (
                p.bssid,
                p.channel,
                p.rssi,
                p.security == WifiSecurity::Wpa2Psk,
            )
        };
        let seq = self.next_seq();
        let frame = if wpa2 {
            if !self.wpa2_authenticated {
                return;
            }
            let Some(tk) = self
                .handshake
                .as_ref()
                .and_then(|h| h.ptk.as_ref())
                .map(|p| p.tk)
            else {
                return;
            };
            let pn = self.tx_pn;
            self.tx_pn = self.tx_pn.wrapping_add(1);
            ethernet_to_from_ds_ccmp(eth, bssid, seq, &tk, pn)
        } else {
            ethernet_to_from_ds(eth, bssid, seq)
        };
        if let Some(f) = frame {
            self.push_rx(ch, rssi, f);
        }
    }

    pub fn pop_rx(&mut self) -> Option<WifiRxFrame> {
        self.rx_queue.pop_front()
    }

    pub fn reset(&mut self) {
        for slot in &mut self.aps {
            slot.next_beacon_ps = None;
        }
        self.clear_assoc();
        self.nonce_counter = 1;
        self.seq_num = 1;
        self.rx_queue.clear();
    }
}
