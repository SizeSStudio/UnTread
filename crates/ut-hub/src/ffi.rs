//! Unavoidable POSIX `getifaddrs` FFI for zero-subprocess Tailscale interface discovery
//! (workspace rule: FFI lives in per-crate `ffi.rs` with `#![allow(unsafe_code)]` and a SAFETY
//! comment per block; `12-rust-migration.md` §0 D28, §7).
#![allow(unsafe_code)]

use std::net::IpAddr;

/// Snapshot of one UP+RUNNING non-loopback interface address returned by the OS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IfAddrRecord {
    pub name: String,
    pub is_p2p: bool,
    pub ip: IpAddr,
}

/// Lists all UP+RUNNING non-loopback IPv4/IPv6 interface addresses on Unix without spawning
/// external binaries (detects both native `tailscaled` and FlClash/mihomo integrated Tailscale).
#[cfg(unix)]
pub(crate) fn list_active_non_loopback_ifaddrs() -> Vec<IfAddrRecord> {
    use std::ffi::CStr;
    use std::net::{Ipv4Addr, Ipv6Addr};

    struct FreeGuard(*mut libc::ifaddrs);
    impl Drop for FreeGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was returned by a successful `libc::getifaddrs` call and is
                // freed exactly once here when `FreeGuard` drops.
                unsafe { libc::freeifaddrs(self.0) };
            }
        }
    }

    let mut addrs: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `addrs` is a valid aligned out-pointer for `libc::getifaddrs`.
    if unsafe { libc::getifaddrs(&mut addrs) } != 0 {
        tracing::warn!(
            error = %std::io::Error::last_os_error(),
            "getifaddrs failed; Tailscale interface auto-detection unavailable (on Linux systemd, ensure RestrictAddressFamilies allows AF_NETLINK)"
        );
        return Vec::new();
    }
    if addrs.is_null() {
        return Vec::new();
    }
    let _guard = FreeGuard(addrs);

    let mut out = Vec::new();
    let mut cur = addrs;
    while !cur.is_null() {
        // SAFETY: `cur` walks the valid linked list allocated by `libc::getifaddrs` until null.
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;

        let flags = ifa.ifa_flags;
        let up = (flags & (libc::IFF_UP as u32)) != 0;
        let running = (flags & (libc::IFF_RUNNING as u32)) != 0;
        let loopback = (flags & (libc::IFF_LOOPBACK as u32)) != 0;
        if !up || !running || loopback || ifa.ifa_addr.is_null() || ifa.ifa_name.is_null() {
            continue;
        }
        let is_p2p = (flags & (libc::IFF_POINTOPOINT as u32)) != 0;
        // SAFETY: `ifa_name` is checked non-null and guaranteed NUL-terminated by POSIX `getifaddrs`.
        let name = unsafe { CStr::from_ptr(ifa.ifa_name) }
            .to_string_lossy()
            .into_owned();
        // SAFETY: `ifa_addr` is checked non-null and points to a valid OS `sockaddr`.
        let family = i32::from(unsafe { (*ifa.ifa_addr).sa_family });
        let ip = if family == libc::AF_INET {
            // SAFETY: `sa_family == AF_INET` guarantees `ifa_addr` holds a `sockaddr_in`;
            // `read_unaligned` avoids alignment assumptions when casting from `sockaddr`.
            let sin = unsafe { std::ptr::read_unaligned(ifa.ifa_addr.cast::<libc::sockaddr_in>()) };
            IpAddr::V4(Ipv4Addr::from(sin.sin_addr.s_addr.to_ne_bytes()))
        } else if family == libc::AF_INET6 {
            // SAFETY: `sa_family == AF_INET6` guarantees `ifa_addr` holds a `sockaddr_in6`;
            // `read_unaligned` avoids alignment assumptions when casting from `sockaddr`.
            let sin6 =
                unsafe { std::ptr::read_unaligned(ifa.ifa_addr.cast::<libc::sockaddr_in6>()) };
            IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr))
        } else {
            continue;
        };
        out.push(IfAddrRecord { name, is_p2p, ip });
    }
    out
}

#[cfg(not(unix))]
pub(crate) fn list_active_non_loopback_ifaddrs() -> Vec<IfAddrRecord> {
    Vec::new()
}
