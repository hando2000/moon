use std::{
    cell::RefCell,
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundPolicy {
    Off,
    AgentOnly,
    All,
}

#[cfg(target_os = "macos")]
use objc2::rc::Retained;
#[cfg(target_os = "macos")]
use objc2_app_kit::NSSound;

// `NSSound` is not `Send`. `play` returns before the buffer finishes, and dropping
// the object stops playback, so each sound stays on the thread that started it
// until its duration has elapsed.
#[cfg(target_os = "macos")]
thread_local! {
    static LIVE_SOUNDS: RefCell<Vec<(Retained<NSSound>, Instant)>> = const { RefCell::new(Vec::new()) };
}

static THROTTLE: Mutex<SoundThrottle> = Mutex::new(SoundThrottle { last_played: None });

fn lock_throttle() -> std::sync::MutexGuard<'static, SoundThrottle> {
    THROTTLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Plays audio bytes through `NSSound` on macOS.
///
/// Returns false when the bytes are not audio, or when another sound started
/// less than two seconds ago.
pub fn play_bytes(bytes: &[u8]) -> bool {
    play_bytes_at(bytes, Instant::now())
}

fn play_bytes_at(bytes: &[u8], now: Instant) -> bool {
    #[cfg(target_os = "macos")]
    drop_finished(now);
    if lock_throttle().cooling_down(now) {
        return false;
    }
    if !start(bytes, now) {
        return false;
    }
    lock_throttle().mark(now);
    true
}

#[cfg(target_os = "macos")]
fn start(bytes: &[u8], now: Instant) -> bool {
    use objc2::AnyThread as _;
    use objc2_foundation::NSData;

    let data = NSData::with_bytes(bytes);
    let Some(sound) = NSSound::initWithData(NSSound::alloc(), &data) else {
        return false;
    };
    if !sound.play() {
        return false;
    }
    let seconds = sound.duration();
    let hold = if seconds.is_finite() && seconds > 0.0 {
        Duration::from_secs_f64(seconds)
    } else {
        Duration::from_millis(50)
    };
    LIVE_SOUNDS.with(|live| live.borrow_mut().push((sound, now + hold)));
    true
}

#[cfg(not(target_os = "macos"))]
fn start(bytes: &[u8], _now: Instant) -> bool {
    bytes.starts_with(b"RIFF")
}

#[cfg(target_os = "macos")]
fn drop_finished(now: Instant) {
    LIVE_SOUNDS.with(|live| {
        live.borrow_mut()
            .retain(|(_, drop_after)| *drop_after > now)
    });
}

#[derive(Default)]
pub struct SoundThrottle {
    last_played: Option<Instant>,
}

impl SoundThrottle {
    pub fn allow(&mut self, now: Instant) -> bool {
        if self.cooling_down(now) {
            return false;
        }
        self.mark(now);
        true
    }

    fn cooling_down(&self, now: Instant) -> bool {
        self.last_played
            .is_some_and(|last| now.saturating_duration_since(last) < Duration::from_secs(2))
    }

    fn mark(&mut self, now: Instant) {
        self.last_played = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn silent_wav() -> Vec<u8> {
        let samples = 160u32;
        let data_size = samples * 2;
        let mut bytes = Vec::with_capacity(44 + data_size as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_size).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&8_000u32.to_le_bytes());
        bytes.extend_from_slice(&16_000u32.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_size.to_le_bytes());
        bytes.extend(std::iter::repeat(0).take(data_size as usize));
        bytes
    }

    #[test]
    fn invalid_audio_data_is_rejected() {
        assert!(!play_bytes(b"not audio"));
    }

    #[test]
    fn second_play_within_two_seconds_is_rejected() {
        let wav = silent_wav();
        let now = Instant::now();
        assert!(play_bytes_at(&wav, now));
        assert!(!play_bytes_at(&wav, now + Duration::from_millis(500)));
        assert!(play_bytes_at(&wav, now + Duration::from_secs(2)));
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
