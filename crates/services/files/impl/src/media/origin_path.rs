//! The pure parts of the media origin (CC3 plan D2): which relative paths are served, their
//! content types and cache headers, and `Range` parsing.

/// The relative path under a grant's prefix, if it is safe to serve: non-empty segments of
/// plain characters, no `.` or `..`, no leading slash, no backslash or control characters.
#[must_use]
pub fn safe_rel(rel: &str) -> Option<&str> {
    if rel.is_empty() || rel.len() > 512 {
        return None;
    }
    let plain = rel
        .split('/')
        .all(|seg| !seg.is_empty() && seg != "." && seg != "..");
    let clean = rel.chars().all(|c| !c.is_control() && c != '\\');
    (plain && clean).then_some(rel)
}

/// The `Content-Type` for a served file, by extension.
#[must_use]
pub fn content_type_of(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, ext)| ext) {
        Some("m3u8") => "application/vnd.apple.mpegurl",
        Some("mp4") => "video/mp4",
        Some("m4s") => "video/iso.segment",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("vtt") => "text/vtt; charset=utf-8",
        Some("json") => "application/json",
        _ => "application/octet-stream",
    }
}

/// The `Cache-Control` for a served file: playlists for a minute, everything else (segments,
/// sprites, peaks, captions) immutable for a year, because keys are never rewritten.
#[must_use]
pub fn cache_control_of(path: &str) -> &'static str {
    if path.ends_with(".m3u8") {
        "private, max-age=60"
    } else {
        "private, max-age=31536000, immutable"
    }
}

/// What a `Range` header asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RangeRequest {
    /// No (usable) header: the whole object.
    Full,
    /// Bytes `start..end` (end exclusive, within the object).
    Part(u64, u64),
    /// Cannot be satisfied: `416`.
    Unsatisfiable,
}

/// Parses a single-range `bytes=` header against an object of `total` bytes. Anything that is
/// not a single `bytes` range is ignored (the whole object is served), as RFC 9110 allows.
#[must_use]
pub fn parse_range(header: Option<&str>, total: u64) -> RangeRequest {
    let Some(spec) = header.and_then(|h| h.trim().strip_prefix("bytes=")) else {
        return RangeRequest::Full;
    };
    if spec.contains(',') {
        return RangeRequest::Full;
    }
    let Some((first, last)) = spec.split_once('-') else {
        return RangeRequest::Full;
    };
    let (first, last) = (first.trim(), last.trim());
    if first.is_empty() {
        // A suffix: the last `n` bytes.
        let Ok(n) = last.parse::<u64>() else {
            return RangeRequest::Full;
        };
        if n == 0 || total == 0 {
            return RangeRequest::Unsatisfiable;
        }
        return RangeRequest::Part(total.saturating_sub(n), total);
    }
    let Ok(start) = first.parse::<u64>() else {
        return RangeRequest::Full;
    };
    let end = if last.is_empty() {
        total
    } else {
        match last.parse::<u64>() {
            Ok(last) => last.saturating_add(1).min(total),
            Err(_) => return RangeRequest::Full,
        }
    };
    if start >= total || start >= end {
        return RangeRequest::Unsatisfiable;
    }
    RangeRequest::Part(start, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_path_rejects_dotdot_and_absolute() {
        for bad in [
            "",
            "/",
            "/etc/passwd",
            "../x",
            "a/../b",
            "a/..",
            "..",
            ".",
            "a/./b",
            "a//b",
            "a/",
            "\\windows",
            "a\\b",
            "a/b\0c",
            "a/\nb",
        ] {
            assert_eq!(safe_rel(bad), None, "{bad:?}");
        }
        for good in [
            "master.m3u8",
            "video/seg_00001.m4s",
            "thumbs/sprite_001.jpg",
            "thumbs.vtt",
            "peaks.json",
            "a.b/c-d_e",
        ] {
            assert_eq!(safe_rel(good), Some(good), "{good}");
        }
    }

    #[test]
    fn content_types_and_caches_follow_the_extension() {
        for (path, ct) in [
            ("master.m3u8", "application/vnd.apple.mpegurl"),
            ("video/index.m3u8", "application/vnd.apple.mpegurl"),
            ("video/init.mp4", "video/mp4"),
            ("video/seg_00001.m4s", "video/iso.segment"),
            ("thumbs/sprite_001.jpg", "image/jpeg"),
            ("thumbs.vtt", "text/vtt; charset=utf-8"),
            ("peaks.json", "application/json"),
            ("whatever.bin", "application/octet-stream"),
        ] {
            assert_eq!(content_type_of(path), ct, "{path}");
        }
        assert_eq!(cache_control_of("master.m3u8"), "private, max-age=60");
        assert_eq!(cache_control_of("audio/index.m3u8"), "private, max-age=60");
        for immutable in [
            "video/seg_00001.m4s",
            "thumbs/sprite_001.jpg",
            "peaks.json",
            "thumbs.vtt",
        ] {
            assert_eq!(
                cache_control_of(immutable),
                "private, max-age=31536000, immutable",
                "{immutable}"
            );
        }
    }

    #[test]
    fn ranges() {
        assert_eq!(parse_range(None, 100), RangeRequest::Full);
        assert_eq!(
            parse_range(Some("bytes=0-9"), 100),
            RangeRequest::Part(0, 10)
        );
        assert_eq!(
            parse_range(Some("bytes=90-"), 100),
            RangeRequest::Part(90, 100)
        );
        assert_eq!(
            parse_range(Some("bytes=-10"), 100),
            RangeRequest::Part(90, 100)
        );
        assert_eq!(
            parse_range(Some("bytes=95-500"), 100),
            RangeRequest::Part(95, 100)
        );
        assert_eq!(
            parse_range(Some("bytes=100-"), 100),
            RangeRequest::Unsatisfiable
        );
        assert_eq!(
            parse_range(Some("bytes=5-2"), 100),
            RangeRequest::Unsatisfiable
        );
        assert_eq!(
            parse_range(Some("bytes=0-0"), 0),
            RangeRequest::Unsatisfiable
        );
        // Not a single bytes range: ignored.
        assert_eq!(parse_range(Some("bytes=0-1,5-6"), 100), RangeRequest::Full);
        assert_eq!(parse_range(Some("items=0-1"), 100), RangeRequest::Full);
        assert_eq!(parse_range(Some("bytes=a-b"), 100), RangeRequest::Full);
    }
}
