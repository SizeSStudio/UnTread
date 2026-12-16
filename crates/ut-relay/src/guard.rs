//! Per-IP self-protection: connection rate, registration-failure bans, and the per-session byte
//! bucket. In memory only; full IPs never reach the log ([`mask_ip`]).
//!
//! Bans only gate `/v1/hub` registrations with a wrong token: peers have nothing to brute-force at
//! the relay layer, and a hub with the right token always gets in (owner direction: block less).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::time::{Duration, Instant};

use crate::config::Limits;

#[derive(Default)]
pub(crate) struct IpGuard {
    buckets: HashMap<IpAddr, (f64, Instant)>,
    failures: HashMap<IpAddr, Vec<Instant>>,
    bans: HashMap<IpAddr, Instant>,
}

impl IpGuard {
    /// Takes one connection token; `false` = over the per-IP rate.
    pub(crate) fn admit(&mut self, ip: IpAddr, now: Instant, l: &Limits) -> bool {
        let cap = f64::from(l.conn_per_min);
        let rate = cap / 60.0;
        let (tokens, at) = self.buckets.entry(ip_key(ip)).or_insert((cap, now));
        *tokens = (*tokens + now.duration_since(*at).as_secs_f64() * rate).min(cap);
        *at = now;
        if *tokens < 1.0 {
            return false;
        }
        *tokens -= 1.0;
        true
    }

    /// `true` while `ip` is banned from registering with a wrong token.
    pub(crate) fn banned(&self, ip: IpAddr, now: Instant) -> bool {
        self.bans.get(&ip_key(ip)).is_some_and(|until| *until > now)
    }

    /// Records a failed registration; returns `true` when it just triggered a ban.
    pub(crate) fn auth_failed(&mut self, ip: IpAddr, now: Instant, l: &Limits) -> bool {
        let key = ip_key(ip);
        let window = Duration::from_secs(l.auth_fail_window_s);
        let list = self.failures.entry(key).or_default();
        list.retain(|t| now.duration_since(*t) < window);
        list.push(now);
        if list.len() >= l.auth_fail_max as usize {
            self.failures.remove(&key);
            self.bans.insert(key, now + Duration::from_secs(l.ban_s));
            return true;
        }
        false
    }

    /// Drops entries that no longer matter so the maps stay small.
    pub(crate) fn prune(&mut self, now: Instant, l: &Limits) {
        let window = Duration::from_secs(l.auth_fail_window_s);
        self.buckets
            .retain(|_, (_, at)| now.duration_since(*at) < Duration::from_secs(60));
        self.failures
            .retain(|_, list| list.iter().any(|t| now.duration_since(*t) < window));
        self.bans.retain(|_, until| *until > now);
    }
}

/// The unit per-IP limits apply to: one IPv4 address, or one IPv6 /64 (a single host or home
/// usually holds a whole /64, so per-address counting would be trivially sidestepped).
pub(crate) fn ip_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return IpAddr::V4(v4);
            }
            let s = v6.segments();
            IpAddr::V6(Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
        }
    }
}

/// Peer → hub byte bucket; going into debt pauses reading from that peer (TCP backpressure),
/// nothing is buffered.
pub(crate) struct ByteBucket {
    tokens: f64,
    at: Instant,
    rate: f64,
    burst: f64,
}

impl ByteBucket {
    pub(crate) fn new(l: &Limits) -> Self {
        let burst = l.session_burst_bytes as f64;
        Self {
            tokens: burst,
            at: Instant::now(),
            rate: l.session_bytes_per_s as f64,
            burst,
        }
    }

    /// Spends `n` bytes; returns how long to pause before reading the next frame.
    pub(crate) fn spend(&mut self, n: usize, now: Instant) -> Option<Duration> {
        self.tokens =
            (self.tokens + now.duration_since(self.at).as_secs_f64() * self.rate).min(self.burst);
        self.at = now;
        self.tokens -= n as f64;
        (self.tokens < 0.0).then(|| Duration::from_secs_f64(-self.tokens / self.rate))
    }
}

/// `203.0.113.7` → `203.0.x.x`; IPv6 keeps the first two groups.
pub(crate) fn mask_ip(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            format!("{}.{}.x.x", o[0], o[1])
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            format!("{:x}:{:x}::x", s[0], s[1])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip() -> IpAddr {
        IpAddr::from([192, 0, 2, 9])
    }

    #[test]
    fn rate_limit_refills_over_time() {
        let l = Limits {
            conn_per_min: 2,
            ..Limits::default()
        };
        let mut g = IpGuard::default();
        let t0 = Instant::now();
        assert!(g.admit(ip(), t0, &l));
        assert!(g.admit(ip(), t0, &l));
        assert!(!g.admit(ip(), t0, &l));
        assert!(g.admit(ip(), t0 + Duration::from_secs(31), &l));
    }

    #[test]
    fn auth_failures_ban_then_expire() {
        let l = Limits {
            auth_fail_max: 2,
            ban_s: 10,
            ..Limits::default()
        };
        let mut g = IpGuard::default();
        let t0 = Instant::now();
        assert!(!g.auth_failed(ip(), t0, &l));
        assert!(g.auth_failed(ip(), t0, &l));
        assert!(g.banned(ip(), t0));
        // A ban never touches the connection rate.
        assert!(g.admit(ip(), t0, &l));
        g.prune(t0 + Duration::from_secs(11), &l);
        assert!(!g.banned(ip(), t0 + Duration::from_secs(11)));
    }

    #[test]
    fn ipv6_counts_per_64() {
        let l = Limits {
            auth_fail_max: 2,
            ..Limits::default()
        };
        let mut g = IpGuard::default();
        let t0 = Instant::now();
        let a: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2:ffff::9".parse().unwrap();
        let other: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        assert!(!g.auth_failed(a, t0, &l));
        assert!(g.auth_failed(b, t0, &l));
        assert!(g.banned(a, t0) && g.banned(b, t0));
        assert!(!g.banned(other, t0));
        let mapped: IpAddr = "::ffff:192.0.2.9".parse().unwrap();
        assert_eq!(ip_key(mapped), ip());
    }

    #[test]
    fn byte_bucket_pauses_when_in_debt() {
        let l = Limits {
            session_bytes_per_s: 1000,
            session_burst_bytes: 1000,
            ..Limits::default()
        };
        let mut b = ByteBucket::new(&l);
        let now = b.at;
        assert_eq!(b.spend(1000, now), None);
        let pause = b.spend(500, now).unwrap();
        assert!((pause.as_secs_f64() - 0.5).abs() < 1e-6);
    }

    #[test]
    fn ips_are_masked() {
        assert_eq!(mask_ip(ip()), "192.0.x.x");
        assert_eq!(mask_ip("2001:db8::1".parse().unwrap()), "2001:db8::x");
    }
}
