//! Per-IP self-protection: connection rate, auth-failure bans, and the per-session byte bucket.
//! In memory only; full IPs never reach the log ([`mask_ip`]).

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use crate::config::Limits;

/// Why an upgrade was refused before it reached routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    Banned,
    RateLimited,
}

#[derive(Default)]
pub(crate) struct IpGuard {
    buckets: HashMap<IpAddr, (f64, Instant)>,
    failures: HashMap<IpAddr, Vec<Instant>>,
    bans: HashMap<IpAddr, Instant>,
}

impl IpGuard {
    /// Checks bans, then takes one connection token.
    pub(crate) fn admit(&mut self, ip: IpAddr, now: Instant, l: &Limits) -> Result<(), Refusal> {
        if self.bans.get(&ip).is_some_and(|until| *until > now) {
            return Err(Refusal::Banned);
        }
        let cap = f64::from(l.conn_per_min);
        let rate = cap / 60.0;
        let (tokens, at) = self.buckets.entry(ip).or_insert((cap, now));
        *tokens = (*tokens + now.duration_since(*at).as_secs_f64() * rate).min(cap);
        *at = now;
        if *tokens < 1.0 {
            return Err(Refusal::RateLimited);
        }
        *tokens -= 1.0;
        Ok(())
    }

    /// Records an auth failure; returns `true` when it just triggered a ban.
    pub(crate) fn auth_failed(&mut self, ip: IpAddr, now: Instant, l: &Limits) -> bool {
        let window = Duration::from_secs(l.auth_fail_window_s);
        let list = self.failures.entry(ip).or_default();
        list.retain(|t| now.duration_since(*t) < window);
        list.push(now);
        if list.len() >= l.auth_fail_max as usize {
            self.failures.remove(&ip);
            self.bans.insert(ip, now + Duration::from_secs(l.ban_s));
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
        assert!(g.admit(ip(), t0, &l).is_ok());
        assert!(g.admit(ip(), t0, &l).is_ok());
        assert_eq!(g.admit(ip(), t0, &l), Err(Refusal::RateLimited));
        assert!(g.admit(ip(), t0 + Duration::from_secs(31), &l).is_ok());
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
        assert_eq!(g.admit(ip(), t0, &l), Err(Refusal::Banned));
        g.prune(t0 + Duration::from_secs(11), &l);
        assert!(g.admit(ip(), t0 + Duration::from_secs(11), &l).is_ok());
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
