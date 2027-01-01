//! Virtual 802.11 Station that detects and joins an MCU-hosted SoftAP (Open or WPA2-PSK).

use std::collections::VecDeque;

use rsemu_core::WifiRxFrame;

use crate::crypto::{
    self, ETHERTYPE_EAPOL, KEY_INFO_ACK, KEY_INFO_MIC, PBKDF2_DEFAULT_ITERATIONS, Ptk,
    RSN_IE_WPA2_CCMP, RSN_IE_WPA2_CCMP_TLV,
};
use crate::ieee80211::{
    self, ETH_HDR_LEN, ParsedMgmtFrame, build_assoc_req_rsn, build_auth, ethernet_to_to_ds,
    ethernet_to_to_ds_ccmp,
};
use crate::telemetry::WifiSecurity;

const DEFAULT_RSSI_DBM: i8 = -40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StaState {
    Scanning,
    Authenticating,
    Associating,
    EapolM1,
    EapolM3,
    Associated,
}

/// Simulated 802.11 client station that automatically connects to an MCU SoftAP.
pub struct VirtualSta {
    sta_mac: [u8; 6],
    password: Option<String>,
    state: StaState,
    target_bssid: Option<[u8; 6]>,
    target_channel: Option<u8>,
    target_ssid: Option<String>,
    target_wpa2: bool,
    ptk: Option<Ptk>,
    wpa2_authenticated: bool,
    tx_pn: u64,
    nonce_counter: u64,
    seq_num: u16,
    rx_queue: VecDeque<WifiRxFrame>,
}

impl VirtualSta {
    pub fn new(sta_mac: [u8; 6], password: Option<String>) -> Self {
        Self {
            sta_mac,
            password,
            state: StaState::Scanning,
            target_bssid: None,
            target_channel: None,
            target_ssid: None,
            target_wpa2: false,
            ptk: None,
            wpa2_authenticated: false,
            tx_pn: 1,
            nonce_counter: 1,
            seq_num: 1,
            rx_queue: VecDeque::new(),
        }
    }

    pub fn is_associated(&self) -> bool {
        matches!(
            self.state,
            StaState::EapolM1 | StaState::EapolM3 | StaState::Associated
        )
    }

    pub fn is_link_ready(&self) -> bool {
        self.state == StaState::Associated
    }

    pub fn is_wpa2_authenticated(&self) -> bool {
        self.wpa2_authenticated
    }

    pub fn connected_ssid(&self) -> Option<String> {
        if self.is_associated() {
            self.target_ssid.clone()
        } else {
            None
        }
    }

    pub fn connected_security(&self) -> WifiSecurity {
        if self.target_wpa2 {
            WifiSecurity::Wpa2Psk
        } else {
            WifiSecurity::Open
        }
    }

    fn next_seq(&mut self) -> u16 {
        let s = self.seq_num;
        self.seq_num = self.seq_num.wrapping_add(1) & 0x0FFF;
        s
    }

    fn gen_snonce(&mut self, bssid: [u8; 6]) -> [u8; 32] {
        let ctr = self.nonce_counter;
        self.nonce_counter = self.nonce_counter.wrapping_add(1);
        let mut seed = Vec::with_capacity(24);
        seed.push(0x5A);
        seed.extend_from_slice(&self.sta_mac);
        seed.extend_from_slice(&bssid);
        seed.extend_from_slice(&ctr.to_le_bytes());
        let h1 = crypto::sha1(&seed);
        seed[0] = 0x5B;
        let h2 = crypto::sha1(&seed);
        let mut out = [0u8; 32];
        out[..20].copy_from_slice(&h1);
        out[20..32].copy_from_slice(&h2[..12]);
        out
    }

    fn push_rx(&mut self, channel: u8, data: Vec<u8>) {
        self.rx_queue.push_back(WifiRxFrame {
            data,
            rssi: DEFAULT_RSSI_DBM,
            channel,
        });
    }

    fn wrap_eapol_to_ds(&mut self, bssid: [u8; 6], ch: u8, eapol: &[u8]) {
        let mut eth = Vec::with_capacity(ETH_HDR_LEN + eapol.len());
        eth.extend_from_slice(&bssid);
        eth.extend_from_slice(&self.sta_mac);
        eth.extend_from_slice(&ETHERTYPE_EAPOL.to_be_bytes());
        eth.extend_from_slice(eapol);
        let seq = self.next_seq();
        if let Some(frame) = ethernet_to_to_ds(&eth, bssid, seq) {
            self.push_rx(ch, frame);
        }
    }

    /// Processes a frame transmitted by the MCU SoftAP.
    /// Returns an extracted Ethernet II frame when a valid FromDS Data frame arrives.
    pub fn handle_tx(&mut self, channel: u8, frame: &[u8]) -> Option<Vec<u8>> {
        if let Some(mgmt) = ieee80211::parse_mgmt_frame(frame) {
            let has_rsn = ieee80211::frame_has_rsn_ie(frame);
            self.handle_mgmt(channel, mgmt, has_rsn);
            return None;
        }
        let target_bssid = self.target_bssid?;
        let hdr = ieee80211::FrameHeader::parse(frame)?;
        if hdr.frame_type != ieee80211::TYPE_DATA || hdr.to_ds || !hdr.from_ds {
            return None;
        }
        if hdr.addr2 != target_bssid {
            return None;
        }

        if !hdr.protected {
            let eth_data = ieee80211::data_to_ethernet(frame)?;
            if eth_data.eth.len() >= ETH_HDR_LEN
                && u16::from_be_bytes([eth_data.eth[12], eth_data.eth[13]]) == ETHERTYPE_EAPOL
            {
                self.handle_eapol_rx(channel, target_bssid, &eth_data.eth[ETH_HDR_LEN..]);
                return None;
            }
            if self.state != StaState::Associated || self.target_wpa2 {
                return None;
            }
            return Some(eth_data.eth);
        }

        if self.state != StaState::Associated || !self.wpa2_authenticated {
            return None;
        }
        let tk = self.ptk.as_ref()?.tk;
        let eth_data = ieee80211::data_to_ethernet_ccmp(frame, Some(&tk))?;
        Some(eth_data.eth)
    }

    fn handle_eapol_rx(&mut self, channel: u8, bssid: [u8; 6], eapol_bytes: &[u8]) {
        let Some(eapol) = crypto::parse_eapol_key(eapol_bytes) else {
            return;
        };
        let ack = (eapol.key_info & KEY_INFO_ACK) != 0;
        let mic = (eapol.key_info & KEY_INFO_MIC) != 0;
        let ch = self.target_channel.unwrap_or(channel);

        if self.state == StaState::EapolM1 && ack && !mic {
            let Some(password) = self.password.clone() else {
                return;
            };
            let ssid = self.target_ssid.clone().unwrap_or_default();
            let pmk = crypto::pbkdf2_hmac_sha1(
                password.as_bytes(),
                ssid.as_bytes(),
                PBKDF2_DEFAULT_ITERATIONS,
            );
            let snonce = self.gen_snonce(bssid);
            let ptk = crypto::derive_ptk(&pmk, &bssid, &self.sta_mac, &eapol.nonce, &snonce);
            let m2 = crypto::build_eapol_m2(
                &ptk.kck,
                &snonce,
                eapol.replay_counter,
                &RSN_IE_WPA2_CCMP_TLV,
            );
            self.ptk = Some(ptk);
            self.state = StaState::EapolM3;
            self.wrap_eapol_to_ds(bssid, ch, &m2);
            tracing::debug!("virtual STA sent EAPOL-Key M2");
        } else if self.state == StaState::EapolM3 && ack && mic {
            let valid = self
                .ptk
                .as_ref()
                .is_some_and(|ptk| crypto::verify_eapol_mic(&ptk.kck, eapol_bytes));
            if !valid {
                tracing::warn!("virtual STA EAPOL-Key M3 MIC verification failed; resetting");
                self.reset_link();
                return;
            }
            let Some(kck) = self.ptk.as_ref().map(|p| p.kck) else {
                return;
            };
            let m4 = crypto::build_eapol_m4(&kck, eapol.replay_counter);
            self.state = StaState::Associated;
            self.wpa2_authenticated = true;
            self.tx_pn = 1;
            self.wrap_eapol_to_ds(bssid, ch, &m4);
            tracing::info!("virtual STA completed WPA2-PSK 4-way handshake");
        }
    }

    fn handle_mgmt(&mut self, channel: u8, mgmt: ParsedMgmtFrame, has_rsn: bool) {
        match (self.state, mgmt) {
            (
                StaState::Scanning,
                ParsedMgmtFrame::Beacon {
                    bssid,
                    ssid,
                    channel: beacon_ch,
                },
            )
            | (
                StaState::Scanning,
                ParsedMgmtFrame::ProbeResp {
                    bssid,
                    ssid,
                    channel: beacon_ch,
                },
            ) => {
                let ch = beacon_ch.unwrap_or(channel);
                self.target_bssid = Some(bssid);
                self.target_channel = Some(ch);
                self.target_ssid = Some(ssid.clone());
                self.target_wpa2 = has_rsn && self.password.is_some();
                self.state = StaState::Authenticating;
                let seq = self.next_seq();
                let auth = build_auth(bssid, self.sta_mac, bssid, 1, 0, seq);
                self.push_rx(ch, auth);
                tracing::info!(
                    ssid = %ssid,
                    channel = ch,
                    wpa2 = self.target_wpa2,
                    "virtual STA detected SoftAP; sending Open Auth"
                );
            }
            (
                StaState::Authenticating,
                ParsedMgmtFrame::Auth {
                    dst,
                    bssid,
                    seq: auth_seq,
                    status,
                    ..
                },
            ) if Some(bssid) == self.target_bssid
                && dst == self.sta_mac
                && auth_seq == 2
                && status == 0 =>
            {
                let ch = self.target_channel.unwrap_or(channel);
                let ssid = self.target_ssid.clone().unwrap_or_default();
                self.state = StaState::Associating;
                let seq = self.next_seq();
                let rsn = if self.target_wpa2 {
                    Some(RSN_IE_WPA2_CCMP.as_slice())
                } else {
                    None
                };
                let req = build_assoc_req_rsn(bssid, self.sta_mac, bssid, &ssid, seq, rsn);
                self.push_rx(ch, req);
                tracing::debug!("virtual STA authenticated; sending AssocReq");
            }
            (
                StaState::Associating,
                ParsedMgmtFrame::AssocResp {
                    dst,
                    bssid,
                    status,
                    aid,
                    ..
                },
            ) if Some(bssid) == self.target_bssid && dst == self.sta_mac && status == 0 => {
                if self.target_wpa2 {
                    self.state = StaState::EapolM1;
                    tracing::info!(aid, "virtual STA associated; awaiting EAPOL-Key M1");
                } else {
                    self.state = StaState::Associated;
                    tracing::info!(aid, "virtual STA associated with MCU SoftAP");
                }
            }
            (_, ParsedMgmtFrame::Deauth { bssid, .. }) if Some(bssid) == self.target_bssid => {
                tracing::info!("virtual STA deauthenticated by MCU SoftAP");
                self.reset_link();
            }
            _ => {}
        }
    }

    fn reset_link(&mut self) {
        self.state = StaState::Scanning;
        self.target_bssid = None;
        self.target_channel = None;
        self.target_ssid = None;
        self.target_wpa2 = false;
        self.ptk = None;
        self.wpa2_authenticated = false;
        self.tx_pn = 1;
    }

    /// Wraps an Ethernet II frame into a ToDS 802.11 Data frame if link is ready.
    pub fn enqueue_from_eth(&mut self, eth: &[u8]) {
        if self.state != StaState::Associated {
            return;
        }
        let (Some(bssid), Some(ch)) = (self.target_bssid, self.target_channel) else {
            return;
        };
        let seq = self.next_seq();
        let frame = if self.target_wpa2 {
            let Some(tk) = self.ptk.as_ref().map(|p| p.tk) else {
                return;
            };
            let pn = self.tx_pn;
            self.tx_pn = self.tx_pn.wrapping_add(1);
            ethernet_to_to_ds_ccmp(eth, bssid, seq, &tk, pn)
        } else {
            ethernet_to_to_ds(eth, bssid, seq)
        };
        if let Some(f) = frame {
            self.push_rx(ch, f);
        }
    }

    pub fn pop_rx(&mut self) -> Option<WifiRxFrame> {
        self.rx_queue.pop_front()
    }

    pub fn reset(&mut self) {
        self.reset_link();
        self.nonce_counter = 1;
        self.seq_num = 1;
        self.rx_queue.clear();
    }
}
