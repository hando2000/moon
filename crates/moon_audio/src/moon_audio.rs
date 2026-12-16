use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundPolicy {
    Off,
    AgentOnly,
    All,
}

#[cfg(target_os = "macos")]
pub fn play_bytes(bytes: &[u8]) -> bool {
    use objc2::AnyThread as _;
    use objc2_app_kit::NSSound;
    use objc2_foundation::NSData;

    let data = NSData::with_bytes(bytes);
    NSSound::initWithData(NSSound::alloc(), &data).is_some_and(|sound| sound.play())
}

#[derive(Default)]
pub struct SoundThrottle {
    last_played: Option<Instant>,
}

impl SoundThrottle {
    pub fn allow(&mut self, now: Instant) -> bool {
        if self
            .last_played
            .is_some_and(|last| now.saturating_duration_since(last) < Duration::from_secs(2))
        {
            return false;
        }
        self.last_played = Some(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn invalid_audio_data_is_rejected() {
        assert!(!play_bytes(b"not audio"));
    }

    #[test]
    fn throttle_allows_a_sound_after_two_seconds() {
        let mut throttle = SoundThrottle::default();
        let now = Instant::now();
        assert!(throttle.allow(now));
        assert!(!throttle.allow(now + Duration::from_millis(1999)));
        assert!(throttle.allow(now + Duration::from_secs(2)));
    }
}
