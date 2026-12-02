//! Bounded, process-local evidence from authenticated outbound connections.
//! Cache synchronization never performs logging, DNS, network or filesystem I/O.
use std::{
    collections::HashMap,
    net::SocketAddr,
    time::{Duration, Instant},
};

const MAX_PEERS: usize = 128;
pub(crate) const LIFETIME: Duration = Duration::from_secs(5 * 60);
const MAX_ENDPOINT_BYTES: usize = 255;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Address {
    endpoint: String,
    generation: u64,
    revision: u64,
    pub(crate) socket: SocketAddr,
    pub(crate) authenticated_at: Instant,
}

#[derive(Default)]
pub(crate) struct Cache {
    entries: HashMap<String, Address>,
}

impl Cache {
    pub(crate) fn get(
        &mut self,
        peer: &str,
        endpoint: &str,
        generation: u64,
        revision: u64,
        now: Instant,
    ) -> std::result::Result<Address, &'static str> {
        let result = match self.entries.get(peer) {
            None => Err("not_cached"),
            Some(entry) if now.saturating_duration_since(entry.authenticated_at) >= LIFETIME => {
                Err("expired")
            }
            Some(entry)
                if entry.endpoint != endpoint
                    || entry.generation != generation
                    || entry.revision != revision =>
            {
                Err("binding_changed")
            }
            Some(entry) => Ok(entry.clone()),
        };
        if result.is_err() {
            self.entries.remove(peer);
        }
        self.entries
            .retain(|_, entry| now.saturating_duration_since(entry.authenticated_at) < LIFETIME);
        result
    }

    pub(crate) fn remember(
        &mut self,
        peer: &str,
        endpoint: &str,
        generation: u64,
        revision: u64,
        socket: SocketAddr,
        now: Instant,
    ) -> bool {
        // Numeric literals cannot need DNS fallback. Oversized caller-selected
        // overrides cannot turn this bounded cache into unbounded string storage.
        if endpoint.len() > MAX_ENDPOINT_BYTES || endpoint.parse::<SocketAddr>().is_ok() {
            return false;
        }
        self.entries
            .retain(|_, entry| now.saturating_duration_since(entry.authenticated_at) < LIFETIME);
        if !self.entries.contains_key(peer)
            && self.entries.len() >= MAX_PEERS
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.authenticated_at)
                .map(|(key, _)| key.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(
            peer.into(),
            Address {
                endpoint: endpoint.into(),
                generation,
                revision,
                socket,
                authenticated_at: now,
            },
        );
        true
    }

    pub(crate) fn discard(&mut self, peer: &str, candidate: &Address) -> bool {
        // An older failed fallback cannot remove a newer authenticated result.
        if self.entries.get(peer) == Some(candidate) {
            self.entries.remove(peer);
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ENDPOINT: &str = "fixture.invalid:42424";
    fn socket() -> SocketAddr {
        "127.0.0.1:42424".parse().unwrap()
    }

    #[test]
    fn expiry_is_not_extended_by_reading_or_successful_fallback_selection() {
        let mut cache = Cache::default();
        let start = Instant::now();
        cache.remember("peer", ENDPOINT, 1, 2, socket(), start);
        assert!(
            cache
                .get(
                    "peer",
                    ENDPOINT,
                    1,
                    2,
                    start + LIFETIME - Duration::from_millis(1)
                )
                .is_ok()
        );
        assert_eq!(
            cache.get("peer", ENDPOINT, 1, 2, start + LIFETIME),
            Err("expired")
        );
        assert!(cache.entries.is_empty());
    }

    #[test]
    fn identity_endpoint_and_membership_revisions_are_independent_bindings() {
        let start = Instant::now();
        for (peer, endpoint, generation, revision) in [
            ("other", ENDPOINT, 1, 2),
            ("peer", "changed.invalid:42424", 1, 2),
            ("peer", "fixture.invalid:42425", 1, 2),
            ("peer", ENDPOINT, 2, 2),
            ("peer", ENDPOINT, 1, 3),
        ] {
            let mut cache = Cache::default();
            cache.remember("peer", ENDPOINT, 1, 2, socket(), start);
            assert!(
                cache
                    .get(peer, endpoint, generation, revision, start)
                    .is_err()
            );
        }
    }

    #[test]
    fn storage_is_bounded_and_stale_failures_cannot_discard_new_results() {
        let start = Instant::now();
        let mut cache = Cache::default();
        assert!(!cache.remember("peer", &"x".repeat(256), 1, 1, socket(), start));
        assert!(!cache.remember("peer", "127.0.0.1:42424", 1, 1, socket(), start));
        for n in 0..MAX_PEERS + 1 {
            cache.remember(
                &format!("{n:064x}"),
                ENDPOINT,
                1,
                1,
                socket(),
                start + Duration::from_millis(n as u64),
            );
        }
        assert_eq!(cache.entries.len(), MAX_PEERS);
        assert!(!cache.entries.contains_key(&format!("{:064x}", 0)));
        let peer = format!("{:064x}", MAX_PEERS);
        let old = cache
            .get(&peer, ENDPOINT, 1, 1, start + Duration::from_secs(1))
            .unwrap();
        cache.remember(
            &peer,
            ENDPOINT,
            1,
            1,
            socket(),
            start + Duration::from_secs(2),
        );
        assert!(!cache.discard(&peer, &old));
        assert!(
            cache
                .get(&peer, ENDPOINT, 1, 1, start + Duration::from_secs(2))
                .is_ok()
        );
    }
}
