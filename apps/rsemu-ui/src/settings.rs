//! Persisted UI preferences: theme mode (`Dark` / `Light`), language (`Zh` / `En`),
//! collapsible sidebar states, last opened project file, and global virtual Wi-Fi environment.

use std::collections::HashMap;
use std::fs;
use std::net::Ipv4Addr;
use std::path::Path;

use rsemu_net::{ApProfile, PortForward, WifiConfig, WifiSecurity};
use serde::{Deserialize, Serialize};

use crate::i18n::Language;

/// UI color theme selectable from the Settings page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

impl ThemeMode {
    pub const fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }
}

/// Wireless security mode persisted for virtual Wi-Fi AP profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WifiSecuritySetting {
    #[default]
    Open,
    Wpa2Psk,
}

impl WifiSecuritySetting {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Wpa2Psk => "WPA2-PSK",
        }
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::Open => Self::Wpa2Psk,
            Self::Wpa2Psk => Self::Open,
        }
    }
}

/// Persisted virtual Access Point profile configured in the global Environment page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiApSetting {
    pub ssid: String,
    #[serde(default)]
    pub security: WifiSecuritySetting,
    #[serde(default)]
    pub password: String,
    #[serde(default = "default_ap_channel")]
    pub channel: u8,
    #[serde(default = "default_ap_rssi")]
    pub rssi: i8,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_ap_channel() -> u8 {
    1
}

fn default_ap_rssi() -> i8 {
    -45
}

fn default_true() -> bool {
    true
}

impl Default for WifiApSetting {
    fn default() -> Self {
        Self {
            ssid: "rsemu-wifi".to_string(),
            security: WifiSecuritySetting::Open,
            password: String::new(),
            channel: 1,
            rssi: -45,
            enabled: true,
        }
    }
}

/// Persisted TCP port-forwarding rule (`127.0.0.1:host_port -> MCU:mcu_port`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortForwardSetting {
    pub host_port: u16,
    pub mcu_port: u16,
}

/// Persisted static DNS A-record override served by the virtual gateway.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DnsEntrySetting {
    pub hostname: String,
    pub ip: String,
}

/// Global virtual wireless & network environment settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentSettings {
    #[serde(default = "default_aps")]
    pub aps: Vec<WifiApSetting>,
    #[serde(default = "default_gateway_ip")]
    pub gateway_ip: String,
    #[serde(default = "default_subnet_prefix")]
    pub subnet_prefix: u8,
    #[serde(default = "default_lease_ip")]
    pub lease_ip: String,
    #[serde(default = "default_true")]
    pub enable_internet_nat: bool,
    #[serde(default)]
    pub join_mcu_softap: bool,
    #[serde(default)]
    pub softap_password: String,
    #[serde(default = "default_port_forwards")]
    pub port_forwards: Vec<PortForwardSetting>,
    #[serde(default)]
    pub dns_entries: Vec<DnsEntrySetting>,
}

fn default_aps() -> Vec<WifiApSetting> {
    vec![WifiApSetting::default()]
}

fn default_gateway_ip() -> String {
    "10.10.0.1".to_string()
}

fn default_subnet_prefix() -> u8 {
    24
}

fn default_lease_ip() -> String {
    "10.10.0.2".to_string()
}

fn default_port_forwards() -> Vec<PortForwardSetting> {
    vec![PortForwardSetting {
        host_port: 18080,
        mcu_port: 80,
    }]
}

impl Default for EnvironmentSettings {
    fn default() -> Self {
        Self {
            aps: default_aps(),
            gateway_ip: default_gateway_ip(),
            subnet_prefix: default_subnet_prefix(),
            lease_ip: default_lease_ip(),
            enable_internet_nat: true,
            join_mcu_softap: false,
            softap_password: String::new(),
            port_forwards: default_port_forwards(),
            dns_entries: Vec::new(),
        }
    }
}

impl EnvironmentSettings {
    /// Converts persisted UI environment settings into a validated `rsemu_net::WifiConfig`.
    pub fn to_wifi_config(&self) -> Result<WifiConfig, String> {
        let gateway_ip: Ipv4Addr = self
            .gateway_ip
            .trim()
            .parse()
            .map_err(|_| format!("invalid gateway IP '{}'", self.gateway_ip))?;
        let lease_ip: Ipv4Addr = self
            .lease_ip
            .trim()
            .parse()
            .map_err(|_| format!("invalid lease IP '{}'", self.lease_ip))?;
        if self.subnet_prefix == 0 || self.subnet_prefix > 30 {
            return Err(format!(
                "subnet prefix '{}' must be between 1 and 30",
                self.subnet_prefix
            ));
        }

        let mut dns_overrides = HashMap::new();
        for entry in &self.dns_entries {
            let host = entry.hostname.trim();
            if host.is_empty() {
                continue;
            }
            let ip: Ipv4Addr = entry
                .ip
                .trim()
                .parse()
                .map_err(|_| format!("invalid DNS IP '{}' for '{host}'", entry.ip))?;
            dns_overrides.insert(host.to_string(), ip);
        }

        let port_forwards = self
            .port_forwards
            .iter()
            .map(|pf| PortForward {
                host_port: pf.host_port,
                mcu_port: pf.mcu_port,
            })
            .collect();

        let (aps, ap_ssid, join_mcu_softap, softap_password) = if self.join_mcu_softap {
            let pwd = self.softap_password.trim();
            let softap_password = if pwd.is_empty() {
                None
            } else {
                Some(pwd.to_string())
            };
            (Vec::new(), None, true, softap_password)
        } else {
            let profiles: Vec<ApProfile> = self
                .aps
                .iter()
                .enumerate()
                .map(|(idx, ap)| ApProfile {
                    ssid: ap.ssid.clone(),
                    bssid: [0x02, 0x52, 0x53, 0x45, 0x4D, idx as u8],
                    channel: ap.channel.clamp(1, 14),
                    rssi: ap.rssi,
                    security: match ap.security {
                        WifiSecuritySetting::Open => WifiSecurity::Open,
                        WifiSecuritySetting::Wpa2Psk => WifiSecurity::Wpa2Psk,
                    },
                    password: ap.password.clone(),
                    enabled: ap.enabled,
                })
                .collect();
            (profiles, None, false, None)
        };

        Ok(WifiConfig {
            ap_ssid,
            aps,
            join_mcu_softap,
            softap_password,
            gateway_ip,
            subnet_prefix: self.subnet_prefix,
            lease_ip,
            port_forwards,
            enable_internet_nat: self.enable_internet_nat,
            dns_overrides,
            ..WifiConfig::default()
        })
    }
}

/// User-facing application settings persisted under `configs/ui_settings.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UiSettings {
    #[serde(default)]
    pub theme: ThemeMode,
    #[serde(default)]
    pub lang: Language,
    #[serde(default)]
    pub left_collapsed: bool,
    #[serde(default)]
    pub right_collapsed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_board: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_firmware: Option<String>,
    #[serde(default)]
    pub env: EnvironmentSettings,
}

impl UiSettings {
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize settings: {e}"))?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create settings dir: {e}"))?;
        }
        fs::write(path, json)
            .map_err(|e| format!("failed to write settings '{}': {e}", path.display()))
    }
}
