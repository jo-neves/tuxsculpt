//! Graphics, devices, sound, network and printing.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;

use super::text::{CatalogId, GpuMatch, Hostname, IpAddress, ProxyUrl, Resolution, SecretRef};

/// Graphics drivers.
#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Graphics {
    /// Driver policy for the whole system.
    pub policy: Option<GraphicsPolicy>,
    /// Driver choices for specific GPUs.
    pub gpus: Option<Vec<Gpu>>,
    /// How a laptop with 2 GPUs uses them.
    pub hybrid: Option<HybridGraphics>,
    /// Play and record video on the GPU.
    pub video_acceleration: Option<bool>,
    /// GPU computing platforms.
    pub compute: Option<Vec<ComputePlatform>>,
    /// Install 32-bit graphics libraries. Turned on by Steam and Wine.
    pub lib32: Option<bool>,
}

/// Which drivers to prefer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum GraphicsPolicy {
    /// The best-supported driver for each GPU.
    Auto,
    /// Open-source drivers only.
    OpenSource,
    /// NVIDIA's own driver. AMD and Intel still use Mesa.
    Proprietary,
}

/// The driver for one GPU.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Gpu {
    /// Which GPU this applies to.
    #[serde(rename = "match")]
    pub matches: GpuMatch,
    /// The driver to use.
    pub driver: GpuDriver,
    /// `current`, or a driver series such as `580`.
    pub branch: Option<String>,
}

/// A graphics driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum GpuDriver {
    /// Open-source driver for AMD, Intel and virtual machines.
    Mesa,
    /// Open-source driver for NVIDIA.
    Nouveau,
    /// NVIDIA's driver with an open kernel module. Its libraries are proprietary.
    NvidiaOpen,
    /// NVIDIA's driver with a proprietary kernel module, for older GPUs.
    NvidiaProprietary,
    /// No graphics libraries, for servers.
    None,
}

/// How a laptop with 2 GPUs uses them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HybridGraphics {
    /// Only the integrated GPU. The NVIDIA GPU is off. Best battery life.
    Integrated,
    /// The NVIDIA GPU runs only the apps you choose.
    Offload,
    /// The NVIDIA GPU runs every app. The integrated GPU only shows the picture.
    Dedicated,
}

/// A GPU computing platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ComputePlatform {
    /// NVIDIA CUDA.
    Cuda,
    /// AMD `ROCm`.
    Rocm,
    /// Intel oneAPI.
    Oneapi,
    /// `OpenCL`.
    Opencl,
}

/// Devices and power.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Hardware {
    /// Monitor setup.
    pub monitors: Option<Vec<Monitor>>,
    /// Touchpad settings.
    pub touchpad: Option<Touchpad>,
    /// Bluetooth.
    pub bluetooth: Option<bool>,
    /// Firmware updates through fwupd.
    pub firmware_updates: Option<bool>,
    /// Processor fixes from Intel or AMD. On by default, except in virtual machines.
    pub microcode: Option<bool>,
    /// Laptop power management.
    pub power: Option<PowerTool>,
    /// Fingerprint reader.
    pub fingerprint: Option<bool>,
    /// Mobile broadband.
    pub mobile_broadband: Option<bool>,
    /// Kernel and drivers for Microsoft Surface devices, from a third-party repo.
    pub surface: Option<bool>,
    /// Virtual machine guest tools. Detected when left out.
    pub guest_tools: Option<bool>,
}

/// A monitor.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Monitor {
    /// Connector name, such as `DP-1`.
    pub name: String,
    /// Resolution, such as `2560x1440`.
    pub resolution: Option<Resolution>,
    /// Refresh rate in hertz.
    pub refresh_hz: Option<PositiveNumber>,
    /// Scale factor, such as `1.25`.
    pub scale: Option<PositiveNumber>,
    /// Position of the top-left corner, in pixels.
    pub position: Option<Position>,
    /// Use this as the main monitor.
    pub primary: Option<bool>,
}

/// A number greater than 0.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "f64", into = "f64")]
#[schemars(!try_from, !into)]
pub struct PositiveNumber(#[schemars(extend("exclusiveMinimum" = 0))] f64);

impl PositiveNumber {
    /// Returns the number.
    #[must_use]
    pub fn get(self) -> f64 {
        self.0
    }
}

impl TryFrom<f64> for PositiveNumber {
    type Error = &'static str;

    fn try_from(number: f64) -> Result<Self, Self::Error> {
        if !number.is_finite() || number <= 0.0 {
            return Err("Use a number greater than 0.");
        }
        Ok(Self(number))
    }
}

impl From<PositiveNumber> for f64 {
    fn from(number: PositiveNumber) -> Self {
        number.0
    }
}

/// A position in pixels.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Position {
    /// Distance from the left.
    pub x: i32,
    /// Distance from the top.
    pub y: i32,
}

/// Touchpad settings.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Touchpad {
    /// Tap to click.
    pub tap_to_click: Option<bool>,
    /// Content follows your fingers when you scroll.
    pub natural_scrolling: Option<bool>,
}

/// Laptop power management.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PowerTool {
    /// No power management tool.
    None,
    /// Power modes built into most desktops.
    PowerProfilesDaemon,
    /// TLP.
    Tlp,
}

/// Apple computers.
#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Apple {
    /// Allow Macs with experimental support, such as M3.
    pub experimental: Option<bool>,
    /// What the function keys do first.
    pub fn_keys: Option<FnKeys>,
    /// Broadcom Wi-Fi driver.
    pub broadcom_wifi: Option<bool>,
    /// Fan control.
    pub fan_control: Option<bool>,
    /// `FaceTime` camera driver.
    pub facetime_camera: Option<bool>,
    /// Copy the Wi-Fi and Bluetooth firmware of a Mac with a T2 chip from macOS.
    pub wifi_firmware: Option<bool>,
}

/// What the function keys do first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum FnKeys {
    /// Brightness, volume and media.
    Media,
    /// F1 to F12.
    Function,
}

/// Sound.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Audio {
    /// Sound server.
    pub server: Option<AudioServer>,
    /// Low-latency sound for music production.
    pub pro_audio: Option<bool>,
}

/// A sound server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AudioServer {
    /// No sound.
    None,
    /// `PipeWire`.
    Pipewire,
    /// `PulseAudio`.
    Pulseaudio,
}

/// Network.
#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Network {
    /// The computer's name.
    pub hostname: Option<Hostname>,
    /// What manages connections.
    pub manager: Option<NetworkManager>,
    /// Settings for specific network interfaces.
    pub interfaces: Option<Vec<NetworkInterface>>,
    /// Wi-Fi networks.
    pub wifi: Option<Vec<Wifi>>,
    /// DNS servers.
    pub dns: Option<Vec<IpAddress>>,
    /// VPN connections.
    pub vpn: Option<Vec<Vpn>>,
    /// Proxy, used during the install and on the new system.
    pub proxy: Option<Proxy>,
}

/// What manages network connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum NetworkManager {
    /// `NetworkManager`.
    Networkmanager,
    /// systemd-networkd. Needs systemd.
    SystemdNetworkd,
    /// iwd.
    Iwd,
    /// `ConnMan`.
    Connman,
}

/// A network interface.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NetworkInterface {
    /// Interface name, such as `enp5s0`.
    pub name: String,
    /// Get an address automatically.
    pub dhcp: Option<bool>,
    /// Fixed addresses with a prefix length, such as `192.168.1.10/24`.
    pub addresses: Option<Vec<String>>,
    /// Gateway address.
    pub gateway: Option<IpAddress>,
}

/// A Wi-Fi network.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Wifi {
    /// Network name.
    pub ssid: String,
    /// Wi-Fi password.
    pub passphrase: Option<SecretRef>,
    /// The network doesn't broadcast its name.
    pub hidden: Option<bool>,
}

/// A VPN connection.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Vpn {
    /// Connection name.
    pub name: String,
    /// VPN type.
    #[serde(rename = "type")]
    pub kind: VpnKind,
    /// The VPN's config file, which contains keys.
    pub config: SecretRef,
}

/// VPN type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum VpnKind {
    /// `WireGuard`.
    Wireguard,
    /// `OpenVPN`.
    Openvpn,
}

/// Proxy.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Proxy {
    /// Proxy for HTTP.
    pub http: Option<ProxyUrl>,
    /// Proxy for HTTPS.
    pub https: Option<ProxyUrl>,
    /// SOCKS proxy.
    pub socks: Option<ProxyUrl>,
    /// User name and password, as `user:password`.
    pub credentials: Option<SecretRef>,
    /// Addresses that skip the proxy.
    pub exceptions: Option<Vec<String>>,
    /// Path of your organization's CA certificate.
    pub ca_certificate: Option<String>,
}

/// Printing and scanning.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Printing {
    /// Printing through CUPS.
    pub cups: Option<bool>,
    /// Printer drivers.
    pub drivers: Option<Vec<CatalogId>>,
    /// Scanning through SANE.
    pub scanning: Option<bool>,
    /// Find printers on the network.
    pub discovery: Option<bool>,
}
