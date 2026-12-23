//! Rust port of `loudness_guard.py`: ITU-R BS.1770 integrated loudness.
//!
//! The Python module tries to import the native `loudness` DLL and, if that
//! fails (e.g. Windows Smart App Control), installs a NumPy fallback into
//! `sys.modules["loudness"]`. In Rust the BS.1770 implementation below is
//! always compiled in; there is no native `loudness` DLL to import.

use std::fmt;
use std::sync::OnceLock;

pub const BLOCK_SECS: f64 = 0.4; // BS.1770 gating block
pub const STEP_SECS: f64 = 0.1; // 75% overlap
pub const ABSOLUTE_GATE_LUFS: f64 = -70.0;
pub const RELATIVE_GATE_LU: f64 = -10.0;
// BS.1770 channel weights (L, R, C, Ls, Rs). Pipecat only sends mono.
pub const CHANNEL_WEIGHTS: [f64; 5] = [1.0, 1.0, 1.0, 1.41, 1.41];

static FALLBACK_REASON: OnceLock<String> = OnceLock::new();

/// Error equivalent of the Python `ValueError` cases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoudnessError(pub String);

impl fmt::Display for LoudnessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LoudnessError {}

/// BS.1770 K-weighting: high-shelf then high-pass, for any sample rate.
///
/// Coefficients are returned as `[b0, b1, b2, a1, a2]` with `a0` normalised to 1.
fn k_weighting(rate: f64) -> [[f64; 5]; 2] {
    let f0 = 1681.974450955533_f64;
    let gain_db = 3.999843853973347_f64;
    let q = 0.7071752369554196_f64;
    let k = (std::f64::consts::PI * f0 / rate).tan();
    let vh = 10.0_f64.powf(gain_db / 20.0);
    let vb = vh.powf(0.4996667741545416);
    let a0 = 1.0 + k / q + k * k;
    let shelf = [
        (vh + vb * k / q + k * k) / a0,
        2.0 * (k * k - vh) / a0,
        (vh - vb * k / q + k * k) / a0,
        2.0 * (k * k - 1.0) / a0,
        (1.0 - k / q + k * k) / a0,
    ];

    let f0 = 38.13547087602444_f64;
    let q = 0.5003270373238773_f64;
    let k = (std::f64::consts::PI * f0 / rate).tan();
    let a0 = 1.0 + k / q + k * k;
    let high_pass = [
        1.0,
        -2.0,
        1.0,
        2.0 * (k * k - 1.0) / a0,
        (1.0 - k / q + k * k) / a0,
    ];

    [shelf, high_pass]
}

/// Apply both K-weighting biquads with zero initial state.
///
/// This is the time-domain equivalent of the Python FFT/impulse-response path:
/// the truncated impulse response convolved with the signal yields the same
/// first `length` samples as running the IIR filter directly.
fn k_weight_channel(samples: &[f64], rate: f64) -> Vec<f64> {
    let mut out = samples.to_vec();
    for [b0, b1, b2, a1, a2] in k_weighting(rate) {
        let mut x1 = 0.0;
        let mut x2 = 0.0;
        let mut y1 = 0.0;
        let mut y2 = 0.0;
        for sample in &mut out {
            let x = *sample;
            let y = b0 * x + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2;
            x2 = x1;
            x1 = x;
            y2 = y1;
            y1 = y;
            *sample = y;
        }
    }
    out
}

fn block_lufs(power: f64) -> f64 {
    -0.691 + 10.0 * power.log10()
}

fn integrated_loudness_impl(channels: &[Vec<f64>], rate: i64) -> Result<f64, LoudnessError> {
    if rate <= 0 {
        return Err(LoudnessError(format!(
            "Sample rate must be positive, got {rate}."
        )));
    }
    let channel_count = channels.len();
    if channel_count == 0 {
        return Err(LoudnessError(
            "Audio must be shaped (samples,) or (samples, channels).".to_string(),
        ));
    }
    if channel_count > CHANNEL_WEIGHTS.len() {
        return Err(LoudnessError(format!(
            "At most {} channels are supported, got {channel_count}.",
            CHANNEL_WEIGHTS.len()
        )));
    }
    let length = channels[0].len();
    if channels.iter().any(|c| c.len() != length) {
        return Err(LoudnessError(
            "Audio must be shaped (samples,) or (samples, channels).".to_string(),
        ));
    }

    let rate_f = rate as f64;
    let block = (BLOCK_SECS * rate_f).round() as usize;
    let step = ((STEP_SECS * rate_f).round() as usize).max(1);
    if length < block {
        return Err(LoudnessError(
            "Audio must be at least one gating block (400 ms) long.".to_string(),
        ));
    }

    let mut energies: Vec<Vec<f64>> = Vec::with_capacity(channel_count);
    for channel in channels {
        let weighted = k_weight_channel(channel, rate_f);
        let mut energy = vec![0.0_f64; length + 1];
        for i in 0..length {
            energy[i + 1] = energy[i] + weighted[i] * weighted[i];
        }
        energies.push(energy);
    }

    let mut powers: Vec<f64> = Vec::new();
    let mut start = 0usize;
    while start + block <= length {
        let mut power = 0.0;
        for (ch, energy) in energies.iter().enumerate() {
            let mean_square = (energy[start + block] - energy[start]) / block as f64;
            power += mean_square * CHANNEL_WEIGHTS[ch];
        }
        powers.push(power);
        start += step;
    }

    let kept: Vec<f64> = powers
        .iter()
        .copied()
        .filter(|&p| block_lufs(p) > ABSOLUTE_GATE_LUFS)
        .collect();
    if kept.is_empty() {
        return Ok(f64::NEG_INFINITY);
    }
    let mean = kept.iter().sum::<f64>() / kept.len() as f64;
    let relative_gate = -0.691 + 10.0 * mean.log10() + RELATIVE_GATE_LU;
    let kept: Vec<f64> = kept
        .into_iter()
        .filter(|&p| block_lufs(p) > relative_gate)
        .collect();
    if kept.is_empty() {
        return Ok(f64::NEG_INFINITY);
    }
    let mean = kept.iter().sum::<f64>() / kept.len() as f64;
    Ok(-0.691 + 10.0 * mean.log10())
}

/// Mono replacement for `loudness.integrated_loudness`: integrated loudness
/// (LUFS), BS.1770. `data` is samples in -1..1. Returns `-inf` when gated out,
/// and an error for invalid rate or audio shorter than 400 ms.
pub fn integrated_loudness(data: &[f64], rate: i64) -> Result<f64, LoudnessError> {
    integrated_loudness_impl(&[data.to_vec()], rate)
}

/// Multichannel variant: `data[channel][sample]` in -1..1, up to 5 channels.
pub fn integrated_loudness_channels(
    data: &[Vec<f64>],
    rate: i64,
) -> Result<f64, LoudnessError> {
    integrated_loudness_impl(data, rate)
}

/// Call before measuring loudness. In the Python module `True` means the
/// native DLL loaded and `False` means the fallback was installed. The Rust
/// port has no native `loudness` DLL, so the built-in BS.1770 implementation
/// is always the fallback: the first call records the reason and returns
/// `false`; repeated calls change nothing and also return `false`.
pub fn install() -> bool {
    FALLBACK_REASON.get_or_init(|| {
        "native loudness DLL is unavailable in the Rust port; using built-in BS.1770 implementation"
            .to_string()
    });
    false
}

/// Why the native DLL did not load (for logging), or `None` before `install()`.
pub fn fallback_reason() -> Option<String> {
    FALLBACK_REASON.get().cloned()
}
