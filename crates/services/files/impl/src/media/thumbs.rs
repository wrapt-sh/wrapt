//! Thumbnail sprites and the WebVTT file that maps time ranges onto tiles.

/// Seconds between two thumbnails (`fps=1/10`).
pub const INTERVAL_S: u64 = 10;
/// Tile width in pixels.
pub const TILE_W: u32 = 160;
/// Tile height in pixels.
pub const TILE_H: u32 = 90;
/// Tiles per row and per column of a sprite (`tile=10x10`).
pub const GRID: u32 = 10;

/// How many thumbnails a recording of `duration_ms` has (one every [`INTERVAL_S`] seconds,
/// starting at 0).
#[must_use]
pub fn thumb_count(duration_ms: u64) -> u32 {
    u32::try_from(duration_ms.div_ceil(INTERVAL_S * 1000)).unwrap_or(u32::MAX)
}

/// The sprite file name for sprite number `n` (from 1): `thumbs/sprite_001.jpg`.
#[must_use]
pub fn sprite_name(n: u32) -> String {
    format!("thumbs/sprite_{n:03}.jpg")
}

/// How many sprites hold `thumbs` thumbnails.
#[must_use]
pub fn sprite_count(thumbs: u32) -> u32 {
    thumbs.div_ceil(GRID * GRID)
}

fn timestamp(ms: u64) -> String {
    let (s, ms) = (ms / 1000, ms % 1000);
    format!("{:02}:{:02}:{:02}.{ms:03}", s / 3600, s / 60 % 60, s % 60)
}

/// `thumbs.vtt`: one cue per thumbnail, `thumbs/sprite_NNN.jpg#xywh=x,y,160,90`.
#[must_use]
pub fn thumbs_vtt(duration_ms: u64) -> String {
    use std::fmt::Write as _;
    let mut out = String::from("WEBVTT\n");
    for i in 0..thumb_count(duration_ms) {
        let start = u64::from(i) * INTERVAL_S * 1000;
        let end = (start + INTERVAL_S * 1000).min(duration_ms);
        let (sprite, tile) = (i / (GRID * GRID) + 1, i % (GRID * GRID));
        let (x, y) = ((tile % GRID) * TILE_W, (tile / GRID) * TILE_H);
        let _ = write!(
            out,
            "\n{} --> {}\n{}#xywh={x},{y},{TILE_W},{TILE_H}\n",
            timestamp(start),
            timestamp(end),
            sprite_name(sprite)
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbs_vtt_cues_cover_duration_with_xywh() {
        // 12 s: two thumbnails, at 0 s and 10 s; the last cue ends at the duration.
        let vtt = thumbs_vtt(12_000);
        assert!(vtt.starts_with("WEBVTT\n"));
        assert!(
            vtt.contains("00:00:00.000 --> 00:00:10.000\nthumbs/sprite_001.jpg#xywh=0,0,160,90\n")
        );
        assert!(
            vtt.contains(
                "00:00:10.000 --> 00:00:12.000\nthumbs/sprite_001.jpg#xywh=160,0,160,90\n"
            )
        );
        assert_eq!(thumb_count(12_000), 2);

        // 1,005 s: 101 thumbnails; the 101st opens the second sprite at its first tile, and the
        // 11th is the first tile of the second row.
        let long = thumbs_vtt(1_005_000);
        assert_eq!(thumb_count(1_005_000), 101);
        assert!(long.contains("thumbs/sprite_001.jpg#xywh=0,90,160,90\n"));
        assert!(
            long.contains("00:16:40.000 --> 00:16:45.000\nthumbs/sprite_002.jpg#xywh=0,0,160,90\n")
        );
        assert_eq!(long.matches("-->").count(), 101);
        // Cues are contiguous and the last one ends at the duration.
        assert!(long.trim_end().ends_with("#xywh=0,0,160,90"));
    }

    #[test]
    fn sprite_names_are_numbered_from_one() {
        assert_eq!(sprite_name(1), "thumbs/sprite_001.jpg");
        assert_eq!(sprite_name(12), "thumbs/sprite_012.jpg");
        assert_eq!(thumb_count(0), 0);
        assert_eq!(thumb_count(1), 1);
        assert_eq!(thumb_count(10_000), 1);
        assert_eq!(thumb_count(10_001), 2);
    }
}
