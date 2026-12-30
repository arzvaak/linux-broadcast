//! Remove low-frequency microphone rumble before noise inference.
use broadcast_afx::SAMPLE_RATE;

pub struct RumbleFilter {
    low: f32,
    coefficient: f32,
}

impl RumbleFilter {
    pub fn new() -> Self {
        let cutoff_hz = 45.0;
        let coefficient = -(-std::f32::consts::TAU * cutoff_hz / SAMPLE_RATE as f32).exp_m1();
        Self {
            low: 0.0,
            coefficient,
        }
    }

    pub fn reset(&mut self) {
        self.low = 0.0;
    }

    pub fn process(&mut self, samples: &mut [f32], intensity: f32) {
        for sample in samples {
            self.low += self.coefficient * (*sample - self.low);
            *sample -= intensity * self.low;
        }
        if self.low.abs() < 1e-20 {
            self.low = 0.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gain(hz: f32) -> f32 {
        let mut filter = RumbleFilter::new();
        let mut input_energy = 0.0;
        let mut output_energy = 0.0;
        for frame in 0..100 {
            let mut samples = [0.0; 480];
            for (i, v) in samples.iter_mut().enumerate() {
                let t = (frame * 480 + i) as f32 / SAMPLE_RATE as f32;
                *v = (std::f32::consts::TAU * hz * t).sin();
            }
            if frame >= 50 {
                input_energy += samples.iter().map(|v| v * v).sum::<f32>();
            }
            filter.process(&mut samples, 1.0);
            if frame >= 50 {
                output_energy += samples.iter().map(|v| v * v).sum::<f32>();
            }
        }
        (output_energy / input_energy).sqrt()
    }

    #[test]
    fn attenuates_rumble_and_preserves_voice_band() {
        assert!(gain(20.0) < 0.42);
        assert!((0.98..=1.0).contains(&gain(300.0)));
    }

    #[test]
    fn zero_intensity_preserves_input_and_reset_clears_history() {
        let mut filter = RumbleFilter::new();
        let mut samples = [0.25; 960];
        filter.process(&mut samples, 0.0);
        assert_eq!(samples, [0.25; 960]);
        filter.reset();
        samples.fill(0.0);
        filter.process(&mut samples, 1.0);
        assert_eq!(samples, [0.0; 960]);
    }
}
