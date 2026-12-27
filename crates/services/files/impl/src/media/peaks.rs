//! Waveform peaks in the BBC audiowaveform data format, version 2 (JSON), computed from 8 kHz
//! mono signed 16-bit little-endian PCM. About 2,000 pixels wide.

/// The pixel count peaks aim for.
pub const TARGET_PIXELS: usize = 2000;

/// A waveform in audiowaveform's v2 layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peaks {
    /// The sample rate of the PCM the peaks were computed from.
    pub sample_rate: u32,
    /// PCM samples summarised by each pixel.
    pub samples_per_pixel: u32,
    /// The number of pixels (`data` holds two values per pixel).
    pub length: usize,
    /// `min, max` pairs, one per pixel.
    pub data: Vec<i16>,
}

/// Summarises little-endian s16 mono PCM into about `pixels` min/max pairs.
#[must_use]
pub fn peaks_from_pcm(pcm: &[u8], sample_rate: u32, pixels: usize) -> Peaks {
    let total = pcm.len() / 2;
    if total == 0 || pixels == 0 {
        return Peaks {
            sample_rate,
            samples_per_pixel: 1,
            length: 0,
            data: Vec::new(),
        };
    }
    let per_pixel = total.div_ceil(pixels).max(1);
    let length = total.div_ceil(per_pixel);
    let mut data = Vec::with_capacity(length * 2);
    for window in pcm[..total * 2].chunks(per_pixel * 2) {
        let (mut min, mut max) = (i16::MAX, i16::MIN);
        for sample in window.as_chunks::<2>().0 {
            let value = i16::from_le_bytes(*sample);
            min = min.min(value);
            max = max.max(value);
        }
        data.push(min);
        data.push(max);
    }
    Peaks {
        sample_rate,
        samples_per_pixel: u32::try_from(per_pixel).unwrap_or(u32::MAX),
        length,
        data,
    }
}

impl Peaks {
    /// The JSON document (`version`, `channels`, `sample_rate`, `samples_per_pixel`, `bits`,
    /// `length`, `data`).
    #[must_use]
    pub fn to_json(&self) -> String {
        let data = self
            .data
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{{\"version\":2,\"channels\":1,\"sample_rate\":{},\"samples_per_pixel\":{},\"bits\":16,\"length\":{},\"data\":[{data}]}}",
            self.sample_rate, self.samples_per_pixel, self.length
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm(samples: &[i16]) -> Vec<u8> {
        samples.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    #[test]
    fn peaks_from_pcm_matches_bbc_v2_layout() {
        // 8,000 samples (one second at 8 kHz) of a 100 Hz sine with amplitude 10,000: eight
        // pixels of 1,000 samples hold ten full periods each.
        let samples: Vec<i16> = (0..8000)
            .map(|i| {
                let t = f64::from(i) / 8000.0;
                (10_000.0 * (2.0 * std::f64::consts::PI * 100.0 * t).sin()).round() as i16
            })
            .collect();
        let peaks = peaks_from_pcm(&pcm(&samples), 8000, 8);
        assert_eq!(peaks.samples_per_pixel, 1000);
        assert_eq!(peaks.length, 8);
        assert_eq!(peaks.data.len(), 16);
        for pair in peaks.data.chunks(2) {
            assert!(pair[0] <= -9_990 && pair[1] >= 9_990, "{pair:?}");
            assert!(pair[0] >= -10_000 && pair[1] <= 10_000, "{pair:?}");
        }
        let json: serde_json::Value = serde_json::from_str(&peaks.to_json()).unwrap();
        assert_eq!(json["version"], 2);
        assert_eq!(json["channels"], 1);
        assert_eq!(json["sample_rate"], 8000);
        assert_eq!(json["samples_per_pixel"], 1000);
        assert_eq!(json["bits"], 16);
        assert_eq!(json["length"], 8);
        assert_eq!(json["data"].as_array().unwrap().len(), 16);
    }

    #[test]
    fn peaks_of_a_ramp_are_exact_and_the_tail_pixel_is_partial() {
        // 2,500 samples over 3 pixels: 834 per pixel, so the last pixel has 832 samples.
        let samples: Vec<i16> = (0..2500).map(|i| i as i16 - 1000).collect();
        let peaks = peaks_from_pcm(&pcm(&samples), 8000, 3);
        assert_eq!(peaks.samples_per_pixel, 834);
        assert_eq!(peaks.length, 3);
        assert_eq!(peaks.data, vec![-1000, -167, -166, 667, 668, 1499]);
    }

    #[test]
    fn peaks_of_silence_or_nothing_are_valid() {
        let empty = peaks_from_pcm(&[], 8000, TARGET_PIXELS);
        assert_eq!((empty.length, empty.data.len()), (0, 0));
        let odd = peaks_from_pcm(&[1, 0, 2], 8000, 4);
        assert_eq!(odd.data, vec![1, 1]);
    }
}
