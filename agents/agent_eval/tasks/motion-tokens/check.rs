
#[cfg(test)]
mod eval_check {
    use crate::{MoonDuration, MoonEasing};

    use std::time::Duration;

    #[test]
    fn durations_and_curves_match_the_design() {
        for (duration, milliseconds) in [
            (MoonDuration::QUICK, 90),
            (MoonDuration::SWIFT, 160),
            (MoonDuration::SMOOTH, 240),
            (MoonDuration::SLOW, 400),
            (MoonDuration::TIDAL, 800),
            (MoonDuration::PHASE_STEP, 150),
            (MoonDuration::ORBIT, 2400),
            (MoonDuration::REDUCED_CROSSFADE, 120),
        ] {
            assert_eq!(duration, Duration::from_millis(milliseconds));
        }
        for (easing, middle) in [
            (MoonEasing::MoonEase, 0.9614),
            (MoonEasing::Tide, 0.5),
            (MoonEasing::Drift, 0.5),
        ] {
            let curve = easing.curve();
            assert_eq!((curve(0.0), curve(1.0)), (0.0, 1.0));
            assert!((curve(0.5) - middle).abs() < 0.002, "{}", curve(0.5));
        }
        assert!((MoonEasing::Moonset.curve())(0.5) < 0.25);
        assert!((MoonEasing::Eclipse.curve())(0.5) < 0.15);
    }
}
