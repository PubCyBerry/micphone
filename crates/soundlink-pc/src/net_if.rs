//! Pure IP-based Windows 10+ network adapter enumeration via `iphlpapi.dll` (`GetAdaptersAddresses`).
//!
//! Zero external dependencies and zero VPN/Tailscale CLI calls: automatically lists every active
//! IPv4 network interface (Wi-Fi, Ethernet, USB Tethering, VPN/WireGuard/Tailscale, etc.)
//! along with its subnet broadcast address for LAN discovery.

#![allow(non_snake_case, non_camel_case_types)]

use core::ffi::c_void;
use core::ptr::null;
use std::net::Ipv4Addr;

#[derive(Clone, Debug)]
pub struct LocalInterface {
    pub adapter_name: String,
    pub ip: Ipv4Addr,
    pub broadcast: Ipv4Addr,
    pub kind: &'static str,
}

#[derive(Clone, Debug)]
pub struct HostNetworkInfo {
    pub hostname: String,
    pub interfaces: Vec<LocalInterface>,
}

const AF_INET: u32 = 2;
const GAA_FLAG_SKIP_ANYCAST: u32 = 0x0002;
const GAA_FLAG_SKIP_MULTICAST: u32 = 0x0004;
const GAA_FLAG_SKIP_DNS_SERVER: u32 = 0x0008;
const IF_OPER_STATUS_UP: u32 = 1;
const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
const IF_TYPE_TUNNEL: u32 = 131;
const IF_TYPE_PROP_VIRTUAL: u32 = 53;
const ERROR_BUFFER_OVERFLOW: u32 = 111;

#[repr(C)]
struct SOCKET_ADDRESS {
    lpSockaddr: *const u8,
    iSockaddrLength: i32,
}

#[repr(C)]
struct IP_ADAPTER_UNICAST_ADDRESS_LH {
    Length: u32,
    Flags: u32,
    Next: *const IP_ADAPTER_UNICAST_ADDRESS_LH,
    Address: SOCKET_ADDRESS,
    PrefixOrigin: u32,
    SuffixOrigin: u32,
    DadState: u32,
    ValidLifetime: u32,
    PreferredLifetime: u32,
    LeaseLifetime: u32,
    OnLinkPrefixLength: u8,
}

// 64-bit Windows IP_ADAPTER_ADDRESSES_LH prefix fields up to OperStatus
#[repr(C)]
struct IP_ADAPTER_ADDRESSES_LH {
    Length: u32,
    IfIndex: u32,
    Next: *const IP_ADAPTER_ADDRESSES_LH,
    AdapterName: *const u8,
    FirstUnicastAddress: *const IP_ADAPTER_UNICAST_ADDRESS_LH,
    FirstAnycastAddress: *const c_void,
    FirstMulticastAddress: *const c_void,
    FirstDnsServerAddress: *const c_void,
    DnsSuffix: *const u16,
    Description: *const u16,
    FriendlyName: *const u16,
    PhysicalAddress: [u8; 8],
    PhysicalAddressLength: u32,
    Flags: u32,
    Mtu: u32,
    IfType: u32,
    OperStatus: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryA(lpLibFileName: *const u8) -> *mut c_void;
    fn GetProcAddress(hModule: *mut c_void, lpProcName: *const u8) -> *const c_void;
}

type FnGetAdaptersAddresses = unsafe extern "system" fn(
    Family: u32,
    Flags: u32,
    Reserved: *const c_void,
    AdapterAddresses: *mut IP_ADAPTER_ADDRESSES_LH,
    SizePointer: *mut u32,
) -> u32;

unsafe fn wide_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(core::slice::from_raw_parts(ptr, len))
}

fn classify_interface(name: &str, desc: &str, if_type: u32, ip: Ipv4Addr) -> &'static str {
    let lower_n = name.to_lowercase();
    let lower_d = desc.to_lowercase();
    let oct = ip.octets();
    if lower_n.contains("rndis") || lower_d.contains("rndis") || lower_d.contains("usb") {
        "USB"
    } else if if_type == IF_TYPE_TUNNEL
        || if_type == IF_TYPE_PROP_VIRTUAL
        || lower_n.contains("vpn")
        || lower_n.contains("tailscale")
        || lower_n.contains("wireguard")
        || lower_d.contains("wintun")
        || lower_d.contains("wireguard")
        || (oct[0] == 100 && (64..=127).contains(&oct[1]))
    {
        "VPN"
    } else if lower_n.contains("wi-fi") || lower_n.contains("wifi") || lower_d.contains("wireless") {
        "Wi-Fi"
    } else {
        "LAN"
    }
}

impl HostNetworkInfo {
    /// Whether `ip` is this computer itself, which is never a device to connect to.
    pub fn is_own(&self, ip: Ipv4Addr) -> bool {
        ip.is_loopback() || self.interfaces.iter().any(|i| i.ip == ip)
    }
}

pub fn query_local_network() -> HostNetworkInfo {
    let hostname = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| String::from("PC"));

    let mut interfaces = Vec::new();

    unsafe {
        let hmod = LoadLibraryA(b"iphlpapi.dll\0".as_ptr());
        if !hmod.is_null() {
            let p = GetProcAddress(hmod, b"GetAdaptersAddresses\0".as_ptr());
            if !p.is_null() {
                let get_addrs: FnGetAdaptersAddresses = core::mem::transmute(p);
                let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
                let mut buf_len: u32 = 16384;
                let mut buf = vec![0u8; buf_len as usize];
                let mut rc = get_addrs(
                    AF_INET,
                    flags,
                    null(),
                    buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH,
                    &mut buf_len,
                );
                if rc == ERROR_BUFFER_OVERFLOW {
                    buf.resize(buf_len as usize, 0);
                    rc = get_addrs(
                        AF_INET,
                        flags,
                        null(),
                        buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH,
                        &mut buf_len,
                    );
                }

                if rc == 0 {
                    let mut cur = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
                    while !cur.is_null() {
                        let ad = &*cur;
                        if ad.OperStatus == IF_OPER_STATUS_UP && ad.IfType != IF_TYPE_SOFTWARE_LOOPBACK {
                            let friendly = wide_to_string(ad.FriendlyName);
                            let desc = wide_to_string(ad.Description);
                            // Skip internal Hyper-V / WSL virtual switches unless explicitly useful
                            let skip_virtual_switch = friendly.contains("vEthernet")
                                || desc.contains("Hyper-V Virtual");

                            let mut ua = ad.FirstUnicastAddress;
                            while !ua.is_null() {
                                let u = &*ua;
                                if !u.Address.lpSockaddr.is_null() && u.Address.iSockaddrLength >= 8 {
                                    let family = core::ptr::read_unaligned(u.Address.lpSockaddr as *const u16);
                                    if family == AF_INET as u16 {
                                        let b = core::slice::from_raw_parts(u.Address.lpSockaddr.add(4), 4);
                                        let ip = Ipv4Addr::new(b[0], b[1], b[2], b[3]);
                                        // Ignore link-local APIPA 169.254.x.x
                                        if !ip.is_loopback() && !(b[0] == 169 && b[1] == 254) && !skip_virtual_switch {
                                            let prefix = u.OnLinkPrefixLength.min(32);
                                            let mask = if prefix == 0 {
                                                0u32
                                            } else {
                                                !0u32 << (32 - prefix)
                                            };
                                            let bcast = Ipv4Addr::from(u32::from(ip) | !mask);
                                            let kind = classify_interface(&friendly, &desc, ad.IfType, ip);
                                            interfaces.push(LocalInterface {
                                                adapter_name: if friendly.is_empty() {
                                                    kind.to_string()
                                                } else {
                                                    friendly.clone()
                                                },
                                                ip,
                                                broadcast: bcast,
                                                kind,
                                            });
                                        }
                                    }
                                }
                                ua = u.Next;
                            }
                        }
                        cur = ad.Next;
                    }
                }
            }
        }
    }

    // Prioritize USB -> Wi-Fi / LAN -> VPN cleanly so primary address is immediately obvious
    interfaces.sort_by_key(|i| match i.kind {
        "USB" => 0,
        "Wi-Fi" => 1,
        "LAN" => 2,
        "VPN" => 3,
        _ => 4,
    });

    HostNetworkInfo {
        hostname,
        interfaces,
    }
}
