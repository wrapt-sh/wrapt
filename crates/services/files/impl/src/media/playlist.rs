//! HLS playlists: the master playlist our code writes (version 7, a separate audio group) and a
//! strict-enough parser for the media playlists ffmpeg writes, used by verification.

/// The video rendition the master playlist lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoStream {
    /// Peak bits per second.
    pub bandwidth: u64,
    /// Pixel width.
    pub width: u32,
    /// Pixel height.
    pub height: u32,
    /// The RFC 6381 codec string, e.g. `avc1.640028`.
    pub codecs: String,
}

/// What the master playlist lists.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MasterSpec {
    /// The video rendition, absent for audio-only media.
    pub video: Option<VideoStream>,
    /// The audio bit rate, absent for silent media.
    pub audio_bandwidth: Option<u64>,
}

/// `master.m3u8`: HLS version 7, independent segments, the audio as an `EXT-X-MEDIA` group.
#[must_use]
pub fn master_playlist(spec: &MasterSpec) -> String {
    use std::fmt::Write as _;
    let mut out = String::from("#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-INDEPENDENT-SEGMENTS\n");
    let audio = spec.audio_bandwidth.unwrap_or(0);
    match (&spec.video, spec.audio_bandwidth) {
        (Some(video), Some(audio_bw)) => {
            out.push_str(
                "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",NAME=\"Audio\",DEFAULT=YES,\
                 AUTOSELECT=YES,CHANNELS=\"1\",URI=\"audio/index.m3u8\"\n",
            );
            let _ = write!(
                out,
                "#EXT-X-STREAM-INF:BANDWIDTH={},RESOLUTION={}x{},CODECS=\"{},mp4a.40.2\",AUDIO=\"audio\"\nvideo/index.m3u8\n",
                video.bandwidth + audio_bw,
                video.width,
                video.height,
                video.codecs
            );
        }
        (Some(video), None) => {
            let _ = write!(
                out,
                "#EXT-X-STREAM-INF:BANDWIDTH={},RESOLUTION={}x{},CODECS=\"{}\"\nvideo/index.m3u8\n",
                video.bandwidth, video.width, video.height, video.codecs
            );
        }
        (None, Some(_)) => {
            let _ = write!(
                out,
                "#EXT-X-STREAM-INF:BANDWIDTH={audio},CODECS=\"mp4a.40.2\"\naudio/index.m3u8\n"
            );
        }
        (None, None) => {}
    }
    out
}

/// One media segment of a playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// `#EXTINF` in milliseconds.
    pub duration_ms: u64,
    /// The segment URI as written, relative to the playlist.
    pub uri: String,
}

/// A parsed media playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaPlaylist {
    /// `#EXT-X-VERSION`.
    pub version: u32,
    /// `#EXT-X-MAP` URI (fMP4 initialisation section).
    pub map_uri: Option<String>,
    /// The segments in order.
    pub segments: Vec<Segment>,
    /// `#EXT-X-ENDLIST` was present (a finished VOD playlist).
    pub endlist: bool,
}

impl MediaPlaylist {
    /// The sum of the segment durations in milliseconds.
    #[must_use]
    pub fn total_ms(&self) -> u64 {
        self.segments.iter().map(|s| s.duration_ms).sum()
    }
}

/// Why a media playlist does not parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid media playlist: {0}")]
pub struct PlaylistError(pub String);

/// Parses a VOD media playlist.
///
/// # Errors
/// The first structural problem: no `#EXTM3U`, an `#EXTINF` without a URI, a bad duration, no
/// `#EXT-X-ENDLIST` or no segments.
pub fn parse_media_playlist(text: &str) -> Result<MediaPlaylist, PlaylistError> {
    let bad = |why: &str| PlaylistError(why.to_owned());
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    if lines.next() != Some("#EXTM3U") {
        return Err(bad("it does not start with #EXTM3U"));
    }
    let (mut version, mut map_uri, mut endlist) = (1u32, None, false);
    let mut segments = Vec::new();
    let mut pending: Option<u64> = None;
    for line in lines {
        if let Some(rest) = line.strip_prefix("#EXT-X-VERSION:") {
            version = rest.parse().map_err(|_| bad("a bad #EXT-X-VERSION"))?;
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            map_uri = rest
                .split(',')
                .find_map(|attr| attr.strip_prefix("URI=\""))
                .and_then(|v| v.strip_suffix('"'))
                .map(ToOwned::to_owned);
        } else if let Some(rest) = line.strip_prefix("#EXTINF:") {
            if pending.is_some() {
                return Err(bad("an #EXTINF without a URI"));
            }
            let seconds: f64 = rest
                .split(',')
                .next()
                .unwrap_or_default()
                .parse()
                .map_err(|_| bad("a bad #EXTINF duration"))?;
            if !seconds.is_finite() || seconds < 0.0 {
                return Err(bad("a bad #EXTINF duration"));
            }
            pending = Some((seconds * 1000.0).round() as u64);
        } else if line == "#EXT-X-ENDLIST" {
            endlist = true;
        } else if !line.starts_with('#') {
            let duration_ms = pending.take().ok_or_else(|| bad("a URI without #EXTINF"))?;
            segments.push(Segment {
                duration_ms,
                uri: line.to_owned(),
            });
        }
    }
    if pending.is_some() {
        return Err(bad("an #EXTINF without a URI"));
    }
    if !endlist {
        return Err(bad("no #EXT-X-ENDLIST"));
    }
    if segments.is_empty() {
        return Err(bad("no segments"));
    }
    Ok(MediaPlaylist {
        version,
        map_uri,
        segments,
        endlist,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn master_playlist_has_audio_group_and_version_7() {
        let text = master_playlist(&MasterSpec {
            video: Some(VideoStream {
                bandwidth: 2_600_000,
                width: 1920,
                height: 1080,
                codecs: "avc1.640028".to_owned(),
            }),
            audio_bandwidth: Some(96_000),
        });
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "#EXTM3U");
        assert!(lines.contains(&"#EXT-X-VERSION:7"));
        assert!(lines.contains(&"#EXT-X-INDEPENDENT-SEGMENTS"));
        let media = lines
            .iter()
            .find(|l| l.starts_with("#EXT-X-MEDIA:"))
            .expect("an audio group");
        assert!(media.contains("TYPE=AUDIO"));
        assert!(media.contains("GROUP-ID=\"audio\""));
        assert!(media.contains("URI=\"audio/index.m3u8\""));
        assert!(media.contains("DEFAULT=YES"));
        let at = lines
            .iter()
            .position(|l| l.starts_with("#EXT-X-STREAM-INF:"))
            .expect("a video variant");
        assert!(lines[at].contains("AUDIO=\"audio\""));
        assert!(lines[at].contains("RESOLUTION=1920x1080"));
        assert!(lines[at].contains("BANDWIDTH=2696000"));
        assert!(lines[at].contains("CODECS=\"avc1.640028,mp4a.40.2\""));
        assert_eq!(lines[at + 1], "video/index.m3u8");
    }

    #[test]
    fn master_playlist_of_audio_only_or_video_only_media() {
        let audio = master_playlist(&MasterSpec {
            video: None,
            audio_bandwidth: Some(96_000),
        });
        assert!(!audio.contains("#EXT-X-MEDIA:"));
        assert!(audio.contains("CODECS=\"mp4a.40.2\""));
        assert!(audio.contains("\naudio/index.m3u8"));
        let video = master_playlist(&MasterSpec {
            video: Some(VideoStream {
                bandwidth: 1_000_000,
                width: 640,
                height: 360,
                codecs: "avc1.64001e".to_owned(),
            }),
            audio_bandwidth: None,
        });
        assert!(!video.contains("#EXT-X-MEDIA:"));
        assert!(!video.contains("AUDIO="));
        assert!(video.contains("\nvideo/index.m3u8"));
    }

    const GOOD: &str = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:6\n\
        #EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-INDEPENDENT-SEGMENTS\n\
        #EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:6.000000,\nseg_00000.m4s\n\
        #EXTINF:5.500000,\nseg_00001.m4s\n#EXT-X-ENDLIST\n";

    #[test]
    fn parses_an_ffmpeg_vod_playlist() {
        let list = parse_media_playlist(GOOD).unwrap();
        assert_eq!(list.version, 7);
        assert_eq!(list.map_uri.as_deref(), Some("init.mp4"));
        assert_eq!(list.segments.len(), 2);
        assert_eq!(list.segments[1].uri, "seg_00001.m4s");
        assert_eq!(list.total_ms(), 11_500);
        assert!(list.endlist);
    }

    #[test]
    fn rejects_broken_playlists() {
        for bad in [
            "",
            "#EXT-X-VERSION:7\n#EXTINF:6.0,\na.m4s\n#EXT-X-ENDLIST\n",
            "#EXTM3U\n#EXTINF:6.0,\n#EXT-X-ENDLIST\n",
            "#EXTM3U\n#EXTINF:abc,\na.m4s\n#EXT-X-ENDLIST\n",
            "#EXTM3U\n#EXTINF:6.0,\na.m4s\n",
            "#EXTM3U\n#EXT-X-ENDLIST\n",
        ] {
            assert!(parse_media_playlist(bad).is_err(), "{bad:?}");
        }
    }
}
