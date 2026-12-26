//! One policy per node, shared by all interactive endpoints including manual
//! dials and replacement sockets. No socket mutation or lifetime dependency.
use arc_swap::ArcSwap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

#[derive(Debug, Default)]
pub struct NetworkPriority {
    disabled: AtomicBool,
    input: AtomicBool,
    audio: ArcSwap<Vec<Arc<AudioPriority>>>,
}

impl NetworkPriority {
    pub fn set_enabled(&self, enabled: bool) {
        self.disabled.store(!enabled, Ordering::Release);
    }

    pub fn set_input(&self, forwarding: bool) {
        if self.input.load(Ordering::Relaxed) != forwarding {
            self.input.store(forwarding, Ordering::Release);
        }
    }

    /// The audio control owner replaces the list on admission changes. Each
    /// realtime stream only updates its own burst counters. Retired writers cannot vote.
    pub fn set_audio_routes(&self, routes: Vec<Arc<AudioPriority>>) {
        self.audio.store(Arc::new(routes));
    }

    pub fn marking(&self) -> bool {
        !self.disabled.load(Ordering::Acquire)
            && (self.input.load(Ordering::Acquire) || self.audio.load().iter().any(|route| route.active()))
    }
}

/// One admitted direction of one media stream. Reliable Sleep and media
/// datagrams can arrive in either order. A new burst supersedes earlier Sleep.
#[derive(Debug, Default)]
pub struct AudioPriority {
    media: AtomicU64,
    slept: AtomicU64,
}

impl AudioPriority {
    pub fn media(&self, burst: u64) {
        if self.media.load(Ordering::Relaxed) != burst {
            self.media.fetch_max(burst, Ordering::Release);
        }
    }

    pub fn sleep(&self, burst: u64) {
        self.slept.fetch_max(burst, Ordering::Release);
    }

    pub fn pause(&self) {
        self.media.store(0, Ordering::Release);
    }

    pub fn active(&self) -> bool {
        self.media.load(Ordering::Acquire) > self.slept.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_routes_ignore_late_media_sleep_and_retired_writers() {
        let priority = NetworkPriority::default();
        let routes: [Arc<AudioPriority>; 4] = std::array::from_fn(|_| Arc::default());
        priority.set_audio_routes(routes.to_vec());
        assert!(!priority.marking());
        for route in &routes {
            route.media(1);
            assert!(priority.marking());
            route.sleep(1);
            route.media(1);
            assert!(!priority.marking());
            route.media(2);
            route.sleep(1);
            assert!(priority.marking());
            route.pause();
            assert!(!priority.marking());
        }
        routes[0].media(2);
        routes[1].media(3);
        priority.set_enabled(false);
        routes[0].sleep(2);
        assert!(!priority.marking());
        priority.set_enabled(true);
        assert!(priority.marking());
        priority.set_audio_routes(vec![routes[0].clone()]);
        routes[1].media(4);
        assert!(!priority.marking());
        priority.set_input(true);
        priority.set_audio_routes(vec![]);
        assert!(priority.marking());
        priority.set_input(false);
        assert!(!priority.marking());
    }
}
