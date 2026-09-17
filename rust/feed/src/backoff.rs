//! Reconnect backoff with jitter. Pure/testable - no I/O.

use rand::Rng;
use std::time::Duration;

#[derive(Debug, Clone, Copy)]
pub struct BackoffConfig {
    pub base: Duration,
    pub max: Duration,
    pub multiplier: f64,
}

impl Default for BackoffConfig {
    fn default() -> Self {
        Self {
            base: Duration::from_millis(500),
            max: Duration::from_secs(30),
            multiplier: 2.0,
        }
    }
}

/// Full-jitter exponential backoff: uniform random in `[0, min(max, base*mult^attempt)]`.
pub fn backoff_delay(cfg: &BackoffConfig, attempt: u32, rng: &mut impl Rng) -> Duration {
    let capped_attempt = attempt.min(20); // avoid overflow in powi
    let raw = cfg.base.as_secs_f64() * cfg.multiplier.powi(capped_attempt as i32);
    let capped = raw.min(cfg.max.as_secs_f64());
    let jittered = rng.gen_range(0.0..=capped.max(0.0));
    Duration::from_secs_f64(jittered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::mock::StepRng;

    #[test]
    fn delay_never_exceeds_configured_max() {
        let cfg = BackoffConfig {
            base: Duration::from_millis(500),
            max: Duration::from_secs(5),
            multiplier: 2.0,
        };
        let mut rng = StepRng::new(u64::MAX, 0); // always returns max -> upper bound of range
        for attempt in 0..30 {
            let d = backoff_delay(&cfg, attempt, &mut rng);
            assert!(
                d <= cfg.max,
                "attempt {attempt} produced {d:?} > max {:?}",
                cfg.max
            );
        }
    }

    #[test]
    fn delay_grows_with_attempt_number_at_zero_jitter() {
        let cfg = BackoffConfig::default();
        let mut rng = StepRng::new(u64::MAX, 0);
        let d0 = backoff_delay(&cfg, 0, &mut rng);
        let d3 = backoff_delay(&cfg, 3, &mut rng);
        assert!(d3 >= d0);
    }
}
