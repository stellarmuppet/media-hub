//! Sample-accurate gain envelopes (linear ramps in dB, attack/release).
//!
//! Used for ducking (e.g. 150 ms attack / 400 ms release), stream/bus gain
//! and mute smoothing (20 ms), and preemption/barge-in fades (<= 50 ms).
//! All ramps are deterministic integer-length sample counts: no zipper noise,
//! no floating-point drift.

/// Gain floor; at or below this gain is treated as digital silence.
pub const SILENCE_DB: f32 = -120.0;
/// Default smoothing time for stream/bus gain and mute changes.
pub const NODE_RAMP_MS: f32 = 20.0;

pub fn db_to_amp(db: f32) -> f32 {
    if !db.is_finite() || db <= SILENCE_DB {
        0.0
    } else {
        10f32.powf(db / 20.0)
    }
}

pub fn amp_to_db(amp: f32) -> f32 {
    if !amp.is_finite() || amp <= 0.0 {
        SILENCE_DB
    } else {
        (20.0 * amp.log10()).max(SILENCE_DB)
    }
}

/// Linear-in-dB envelope with separate attack (lowering gain) and release
/// (raising gain) times in milliseconds.
#[derive(Debug, Clone)]
pub struct DbEnvelope {
    sample_rate: u32,
    attack_ms: f32,
    release_ms: f32,
    ramp_from: f32,
    ramp_to: f32,
    ramp_total: u32,
    ramp_pos: u32,
}

impl DbEnvelope {
    pub fn new(initial_db: f32, attack_ms: f32, release_ms: f32, sample_rate: u32) -> Self {
        Self {
            sample_rate: sample_rate.max(1),
            attack_ms: attack_ms.max(0.0),
            release_ms: release_ms.max(0.0),
            ramp_from: initial_db,
            ramp_to: initial_db,
            ramp_total: 0,
            ramp_pos: 0,
        }
    }

    /// Jump to a value with no ramp (initial state only).
    pub fn reset_immediate(&mut self, db: f32) {
        self.ramp_from = db;
        self.ramp_to = db;
        self.ramp_total = 0;
        self.ramp_pos = 0;
    }

    pub fn target_db(&self) -> f32 {
        self.ramp_to
    }

    /// Current value in dB (interpolated mid-ramp).
    pub fn current_db(&self) -> f32 {
        if self.ramp_total == 0 || self.ramp_pos >= self.ramp_total {
            self.ramp_to
        } else {
            let frac = self.ramp_pos as f32 / self.ramp_total as f32;
            self.ramp_from + (self.ramp_to - self.ramp_from) * frac
        }
    }

    pub fn is_settled(&self) -> bool {
        self.ramp_total == 0 || self.ramp_pos >= self.ramp_total
    }

    /// Ramp to `target_db` (no-op if already targeting it and settled or
    /// already ramping toward it).
    pub fn set_target(&mut self, target_db: f32) {
        if target_db == self.ramp_to {
            return;
        }
        let from = self.current_db();
        let duration_ms = if target_db < from {
            self.attack_ms
        } else {
            self.release_ms
        };
        let total = (duration_ms * self.sample_rate as f32 / 1000.0).round() as u32;
        if total == 0 || from == target_db {
            self.ramp_from = target_db;
            self.ramp_to = target_db;
            self.ramp_total = 0;
            self.ramp_pos = 0;
        } else {
            self.ramp_from = from;
            self.ramp_to = target_db;
            self.ramp_total = total;
            self.ramp_pos = 0;
        }
    }

    /// Advance one sample and return the gain in dB.
    pub fn next_db(&mut self) -> f32 {
        if self.ramp_pos < self.ramp_total {
            self.ramp_pos += 1;
        }
        self.current_db()
    }

    /// Advance one sample and return linear amplitude.
    pub fn next_amp(&mut self) -> f32 {
        db_to_amp(self.next_db())
    }

    /// Fill `out` with linear amplitudes for consecutive samples.
    pub fn fill_amps(&mut self, out: &mut [f32]) {
        for slot in out.iter_mut() {
            *slot = self.next_amp();
        }
    }

    /// Fill `out` with dB values for consecutive samples.
    pub fn fill_db(&mut self, out: &mut [f32]) {
        for slot in out.iter_mut() {
            *slot = self.next_db();
        }
    }
}

/// Linear amplitude fade over a fixed number of samples (barge-in /
/// preemption ramp to silence, <= 50 ms).
#[derive(Debug, Clone)]
pub struct LinearFade {
    total: u32,
    pos: u32,
}

impl LinearFade {
    pub fn new(total_samples: u32) -> Self {
        Self {
            total: total_samples,
            pos: 0,
        }
    }

    pub fn done(&self) -> bool {
        self.pos >= self.total
    }

    pub fn position(&self) -> u32 {
        self.pos
    }

    pub fn total(&self) -> u32 {
        self.total
    }

    pub fn next_amp(&mut self) -> f32 {
        if self.pos >= self.total {
            return 0.0;
        }
        let amp = 1.0 - self.pos as f32 / self.total as f32;
        self.pos += 1;
        amp
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_amp_roundtrip_and_floor() {
        assert!((db_to_amp(0.0) - 1.0).abs() < 1e-6);
        assert!((db_to_amp(-12.0) - 0.251_188_64).abs() < 1e-5);
        assert_eq!(db_to_amp(SILENCE_DB), 0.0);
        assert_eq!(db_to_amp(-200.0), 0.0);
        assert!((amp_to_db(0.5) - -6.0206).abs() < 1e-3);
        assert_eq!(amp_to_db(0.0), SILENCE_DB);
    }

    #[test]
    fn duck_attack_150ms_and_release_400ms_golden() {
        // Golden numbers: 150 ms at 48 kHz = 7200 samples; 400 ms = 19200.
        let mut env = DbEnvelope::new(0.0, 150.0, 400.0, 48_000);
        env.set_target(-12.0);
        assert!(!env.is_settled());

        let mut amps = [0.0_f32; 7200];
        env.fill_amps(&mut amps);
        // First sample: 0 - 12/7200 dB -> ~-0.001667 dB.
        let expected_first_db = -12.0 / 7200.0;
        assert!((amp_to_db(amps[0]) - expected_first_db).abs() < 1e-4);
        // Midpoint of the ramp (sample 3600) is exactly -6 dB.
        assert!((amp_to_db(amps[3599]) - (-6.0)).abs() < 1e-3);
        // Last sample reaches the target -12 dB.
        assert!((amp_to_db(amps[7199]) - (-12.0)).abs() < 1e-3);
        assert!((amps[7199] - db_to_amp(-12.0)).abs() < 1e-5);
        assert!(env.is_settled());
        assert_eq!(env.current_db(), -12.0);

        // Hold at -12 dB.
        let mut hold = [0.0_f32; 480];
        env.fill_amps(&mut hold);
        assert!(hold.iter().all(|&a| (a - db_to_amp(-12.0)).abs() < 1e-6));

        // Release back to 0 dB over 400 ms = 19200 samples.
        env.set_target(0.0);
        let mut release = vec![0.0_f32; 19_200];
        env.fill_amps(&mut release);
        assert!((amp_to_db(release[0]) - (-12.0 + 12.0 / 19_200.0)).abs() < 1e-3);
        assert!((amp_to_db(release[9_599]) - (-6.0)).abs() < 1e-3);
        assert!((release[19_199] - 1.0).abs() < 1e-5);
        assert!(env.is_settled());
    }

    #[test]
    fn retarget_mid_ramp_is_continuous() {
        let mut env = DbEnvelope::new(0.0, 100.0, 100.0, 48_000);
        env.set_target(-12.0);
        for _ in 0..2400 {
            env.next_db();
        }
        assert!((env.current_db() - -6.0).abs() < 1e-3);
        env.set_target(0.0);
        // Starts from current -6 dB, not from -12 or 0.
        let first = env.next_db();
        assert!(first > -6.0 && first < -5.9, "first {first}");
    }

    #[test]
    fn zero_ms_ramp_jumps_immediately() {
        let mut env = DbEnvelope::new(0.0, 0.0, 0.0, 48_000);
        env.set_target(SILENCE_DB);
        assert_eq!(env.next_db(), SILENCE_DB);
        assert_eq!(env.next_amp(), 0.0);
    }

    #[test]
    fn preemption_fade_is_50ms_linear_to_zero() {
        // 50 ms at 48 kHz = 2400 samples.
        let mut fade = LinearFade::new(2400);
        let first = fade.next_amp();
        assert!((first - 1.0).abs() < 1e-6);
        let mut last = 0.0;
        let mut count = 1;
        while !fade.done() {
            last = fade.next_amp();
            count += 1;
        }
        assert_eq!(count, 2400);
        assert!(last > 0.0 && last < 0.001);
        assert_eq!(fade.next_amp(), 0.0);
        assert!(fade.done());
    }
}
