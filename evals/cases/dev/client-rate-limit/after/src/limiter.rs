use std::collections::HashMap;
use std::net::IpAddr;
use std::time::Instant;

struct Bucket {
    tokens: u32,
    refilled_at: Instant,
}

/// A token bucket for each client address.
pub struct Limiter {
    rate_per_second: u32,
    burst: u32,
    buckets: HashMap<IpAddr, Bucket>,
}

impl Limiter {
    pub fn new(rate_per_second: u32, burst: u32) -> Self {
        Limiter { rate_per_second, burst, buckets: HashMap::new() }
    }

    /// Whether `client` may make a request at `now`, taking a token if so.
    pub fn allow(&mut self, client: IpAddr, now: Instant) -> bool {
        let burst = self.burst;
        let bucket =
            self.buckets.entry(client).or_insert(Bucket { tokens: burst, refilled_at: now });
        let elapsed = now.saturating_duration_since(bucket.refilled_at);
        let earned = elapsed.as_secs() * u64::from(self.rate_per_second);
        let tokens = u64::from(bucket.tokens).saturating_add(earned).min(u64::from(burst));
        bucket.tokens = u32::try_from(tokens).unwrap_or(burst);
        bucket.refilled_at = now;
        if bucket.tokens == 0 {
            return false;
        }
        bucket.tokens -= 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;
    use std::time::Duration;

    use super::*;

    const CLIENT: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

    #[test]
    fn a_burst_is_allowed_and_the_next_request_refused() {
        let mut limiter = Limiter::new(1, 3);
        let now = Instant::now();

        assert!((0..3).all(|_| limiter.allow(CLIENT, now)));
        assert!(!limiter.allow(CLIENT, now));
    }

    #[test]
    fn tokens_come_back_over_time() {
        let mut limiter = Limiter::new(1, 1);
        let now = Instant::now();

        assert!(limiter.allow(CLIENT, now));
        assert!(limiter.allow(CLIENT, now + Duration::from_secs(2)));
    }
}
