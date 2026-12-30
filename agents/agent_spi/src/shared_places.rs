//! The one agent limit that Orbit sessions and Studio runs share. Studio does not go through
//! the session directory, so a count is all the two sides know about each other.

/// Agent runs that Studio has going. Orbit reads it before it starts a waiting session.
#[derive(Default)]
pub struct StudioRuns(std::sync::atomic::AtomicUsize);

impl gpui::Global for StudioRuns {}

impl StudioRuns {
    pub fn count(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Takes `&mut self` so that the count can only change through `update_global` and friends,
    /// which wake the observers that start Orbit's waiting sessions.
    pub fn set(&mut self, count: usize) {
        *self.0.get_mut() = count;
    }
}

/// How many sessions Orbit may run at once: `limit - min(studio, limit - 1)`.
pub fn places_for_orbit(limit: usize, studio: usize) -> usize {
    limit - studio.min(limit.saturating_sub(1))
}

/// Whether Studio may start one more run (`SBR-11`).
pub fn studio_may_start(limit: usize, orbit: usize, studio: usize) -> bool {
    // A limit of one would otherwise leave Studio no place at all.
    let studio_places = limit.saturating_sub(1).max(1);
    orbit.saturating_add(studio) < limit && studio < studio_places
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sbr_11_orbit_places_for_limits_one_to_six() {
        // One row per limit, one column per number of Studio runs, from none to seven.
        let expected = [
            [1, 1, 1, 1, 1, 1, 1, 1],
            [2, 1, 1, 1, 1, 1, 1, 1],
            [3, 2, 1, 1, 1, 1, 1, 1],
            [4, 3, 2, 1, 1, 1, 1, 1],
            [5, 4, 3, 2, 1, 1, 1, 1],
            [6, 5, 4, 3, 2, 1, 1, 1],
        ];
        for (limit, row) in (1..).zip(expected) {
            for (studio, places) in row.into_iter().enumerate() {
                assert_eq!(places_for_orbit(limit, studio), places, "{limit} {studio}");
            }
        }
        assert_eq!(places_for_orbit(0, 3), 0);
    }

    #[test]
    fn fr_ctrl_03_ac1_studio_stays_under_the_limit_and_leaves_orbit_a_place() {
        for limit in 2..=6 {
            for orbit in 0..=7 {
                for studio in 0..=7 {
                    assert_eq!(
                        studio_may_start(limit, orbit, studio),
                        orbit + studio < limit && studio < limit - 1,
                        "{limit} {orbit} {studio}"
                    );
                }
            }
        }
        // With a limit of one Studio runs a single agent, and only while Orbit is idle.
        assert!(studio_may_start(1, 0, 0));
        assert!(!studio_may_start(1, 1, 0));
        assert!(!studio_may_start(1, 0, 1));
        assert!(!studio_may_start(0, 0, 0));
    }
}
