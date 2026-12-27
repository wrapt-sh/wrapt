//! The packaging profile (CC3 plan D3, ADR-0041): what ffprobe says about the source, the
//! remux-or-transcode decision, and the exact ffmpeg and ffprobe argument vectors. Pure code: it
//! builds argv, it runs nothing. Paths are relative to the work directory the toolchain runs in.

use serde_json::Value;

/// The most video height the packaging produces; it never scales up.
pub const MAX_HEIGHT: u32 = 1080;
/// The longest keyframe interval a copied video may have, in seconds.
pub const MAX_COPY_GOP_S: f64 = 4.0;
/// How far into the source keyframes are inspected, in seconds.
pub const KEYFRAME_WINDOW_S: u64 = 120;

/// The video stream of the source.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoInfo {
    /// ffprobe's codec name, e.g. `h264`.
    pub codec: String,
    /// The profile name, e.g. `High`.
    pub profile: Option<String>,
    /// The level as ffprobe reports it, e.g. `40` for 4.0.
    pub level: Option<u32>,
    /// Pixel width.
    pub width: u32,
    /// Pixel height.
    pub height: u32,
    /// The pixel format, e.g. `yuv420p`.
    pub pix_fmt: Option<String>,
    /// The frame rate is constant.
    pub cfr: bool,
    /// The longest gap between keyframes in the first [`KEYFRAME_WINDOW_S`] seconds.
    pub max_gop_s: Option<f64>,
}

/// The audio stream of the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioInfo {
    /// ffprobe's codec name, e.g. `aac`.
    pub codec: String,
}

/// What ffprobe found.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceInfo {
    /// The container duration in milliseconds.
    pub duration_ms: u64,
    /// The first video stream.
    pub video: Option<VideoInfo>,
    /// The first audio stream.
    pub audio: Option<AudioInfo>,
}

/// How the video is produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoMode {
    /// `-c:v copy`.
    Remux,
    /// `libx264` at the profile's settings.
    Transcode,
}

/// Why the source cannot be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unreadable probe output: {0}")]
pub struct ProbeError(pub String);

/// The height the packaged video has: the source's, capped, never larger.
#[must_use]
pub fn target_height(source_height: u32) -> u32 {
    source_height.min(MAX_HEIGHT)
}

/// Copy when the source is already what the profile needs; transcode otherwise.
#[must_use]
pub fn video_mode(video: &VideoInfo) -> VideoMode {
    let copyable = video.codec == "h264"
        && video.cfr
        && video.max_gop_s.is_some_and(|gop| gop <= MAX_COPY_GOP_S)
        && video.pix_fmt.as_deref().is_none_or(|p| p == "yuv420p")
        && video.height <= MAX_HEIGHT
        && video.width <= 1920;
    if copyable {
        VideoMode::Remux
    } else {
        VideoMode::Transcode
    }
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).to_owned()).collect()
}

/// The quiet, non-interactive start every ffmpeg run shares.
fn ffmpeg_base(source: &str) -> Vec<String> {
    strings(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-y",
        "-i",
        source,
    ])
}

/// `ffprobe` over the streams and the container.
#[must_use]
pub fn probe_args(file: &str) -> Vec<String> {
    strings(&[
        "-v",
        "error",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
        file,
    ])
}

/// `ffprobe` over the keyframe flags of the first video stream's first two minutes.
#[must_use]
pub fn keyframe_args(file: &str) -> Vec<String> {
    let window = format!("%{KEYFRAME_WINDOW_S}");
    strings(&[
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        "packet=pts_time,flags",
        "-read_intervals",
        &window,
        "-print_format",
        "json",
        file,
    ])
}

/// `ffprobe` of a packaged playlist: its container duration.
#[must_use]
pub fn output_probe_args(playlist: &str) -> Vec<String> {
    strings(&[
        "-v",
        "error",
        "-print_format",
        "json",
        "-show_entries",
        "format=duration",
        playlist,
    ])
}

/// `ffprobe` of a packaged video playlist: the codec, profile and level of its video stream.
#[must_use]
pub fn output_video_args(playlist: &str) -> Vec<String> {
    strings(&[
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=codec_name,profile,level",
        "-print_format",
        "json",
        playlist,
    ])
}

/// The profile and level of the packaged video stream, as [`output_video_args`] reports them.
/// `None` when the answer names no H.264 stream.
#[must_use]
pub fn parse_output_video(out: &[u8]) -> Option<(Option<String>, Option<u32>)> {
    let doc: Value = serde_json::from_slice(out).ok()?;
    let stream = doc.get("streams")?.as_array()?.first()?;
    if text(stream, "codec_name").as_deref() != Some("h264") {
        return None;
    }
    let level = number(stream, "level").map(|l| l as u32);
    Some((text(stream, "profile"), level))
}

/// Reads the two ffprobe documents.
///
/// # Errors
/// [`ProbeError`] when either is not the expected JSON or the source has neither video nor
/// audio.
pub fn parse_source(streams: &[u8], keyframes: &[u8]) -> Result<SourceInfo, ProbeError> {
    let doc: Value = serde_json::from_slice(streams).map_err(|_| unreadable("streams"))?;
    let packets: Value = serde_json::from_slice(keyframes).map_err(|_| unreadable("keyframes"))?;
    let duration_ms = duration_of(doc.get("format"))?;
    let all = doc.get("streams").and_then(Value::as_array);
    let of_kind = |kind: &str| {
        all.into_iter()
            .flatten()
            .find(|s| s.get("codec_type").and_then(Value::as_str) == Some(kind))
    };
    let video = of_kind("video").map(|s| video_of(s, &packets, duration_ms));
    let audio = of_kind("audio").map(|s| AudioInfo {
        codec: text(s, "codec_name").unwrap_or_default(),
    });
    if video.is_none() && audio.is_none() {
        return Err(ProbeError(
            "the file has no video or audio stream".to_owned(),
        ));
    }
    Ok(SourceInfo {
        duration_ms,
        video,
        audio,
    })
}

fn unreadable(what: &str) -> ProbeError {
    ProbeError(format!("the {what} document is not JSON"))
}

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(ToOwned::to_owned)
}

fn number(v: &Value, key: &str) -> Option<f64> {
    match v.get(key)? {
        Value::String(s) => s.parse().ok(),
        other => other.as_f64(),
    }
}

fn duration_of(format: Option<&Value>) -> Result<u64, ProbeError> {
    let seconds = format
        .and_then(|f| number(f, "duration"))
        .filter(|d| d.is_finite() && *d > 0.0)
        .ok_or_else(|| ProbeError("the file has no duration".to_owned()))?;
    Ok((seconds * 1000.0).round() as u64)
}

/// `"30000/1001"` or `"25"` as a number.
fn rate(v: &Value, key: &str) -> Option<f64> {
    let raw = v.get(key)?.as_str()?;
    let (num, den) = raw.split_once('/').unwrap_or((raw, "1"));
    let (num, den): (f64, f64) = (num.parse().ok()?, den.parse().ok()?);
    (den > 0.0 && num > 0.0).then(|| num / den)
}

fn video_of(s: &Value, packets: &Value, duration_ms: u64) -> VideoInfo {
    let cfr = match (rate(s, "r_frame_rate"), rate(s, "avg_frame_rate")) {
        (Some(declared), Some(average)) => (declared - average).abs() / declared < 0.01,
        _ => false,
    };
    VideoInfo {
        codec: text(s, "codec_name").unwrap_or_default(),
        profile: text(s, "profile"),
        level: number(s, "level").map(|l| l as u32),
        width: number(s, "width").map_or(0, |w| w as u32),
        height: number(s, "height").map_or(0, |h| h as u32),
        pix_fmt: text(s, "pix_fmt"),
        cfr,
        max_gop_s: longest_gop(packets, duration_ms),
    }
}

/// The longest gap between keyframes in the inspected window, counting the stretch from the
/// last keyframe to the end of the window; `None` without any keyframe.
fn longest_gop(packets: &Value, duration_ms: u64) -> Option<f64> {
    let mut times: Vec<f64> = packets
        .get("packets")?
        .as_array()?
        .iter()
        .filter(|p| {
            p.get("flags")
                .and_then(Value::as_str)
                .is_some_and(|f| f.starts_with('K'))
        })
        .filter_map(|p| number(p, "pts_time"))
        .collect();
    times.sort_by(f64::total_cmp);
    let first = *times.first()?;
    let end = (duration_ms as f64 / 1000.0).min(KEYFRAME_WINDOW_S as f64);
    let mut longest = first.max(0.0);
    for pair in times.windows(2) {
        longest = longest.max(pair[1] - pair[0]);
    }
    let last = *times.last()?;
    Some(longest.max(end - last))
}

/// The duration in milliseconds of an `ffprobe -show_entries format=duration` answer.
///
/// # Errors
/// [`ProbeError`] when there is no usable duration.
pub fn parse_duration_ms(output: &[u8]) -> Result<u64, ProbeError> {
    let doc: Value = serde_json::from_slice(output).map_err(|_| unreadable("duration"))?;
    duration_of(doc.get("format"))
}

/// ffmpeg arguments for the HLS video rendition: `video/index.m3u8`, `video/init.mp4` and
/// `video/seg_NNNNN.m4s`.
#[must_use]
pub fn video_hls_args(source: &str, mode: VideoMode) -> Vec<String> {
    let mut args = ffmpeg_base(source);
    args.extend(strings(&["-map", "0:v:0", "-an"]));
    match mode {
        VideoMode::Remux => args.extend(strings(&["-c:v", "copy"])),
        VideoMode::Transcode => args.extend(strings(&[
            "-vf",
            // Even width, height capped at 1080, never scaled up.
            "scale=-2:min(1080\\,ih)",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-profile:v",
            "high",
            "-pix_fmt",
            "yuv420p",
            "-crf",
            "23",
            "-maxrate",
            "2500k",
            "-bufsize",
            "5000k",
            // A keyframe every two seconds, whatever the frame rate.
            "-force_key_frames",
            "expr:gte(t,n_forced*2)",
            "-sc_threshold",
            "0",
        ])),
    }
    args.extend(hls_output("video"));
    args
}

/// The HLS muxer settings and the playlist path of one rendition directory.
fn hls_output(dir: &str) -> Vec<String> {
    let mut args = strings(&[
        "-f",
        "hls",
        "-hls_time",
        "6",
        "-hls_playlist_type",
        "vod",
        "-hls_segment_type",
        "fmp4",
        "-hls_flags",
        "independent_segments",
        "-hls_fmp4_init_filename",
        "init.mp4",
    ]);
    args.push("-hls_segment_filename".to_owned());
    args.push(format!("{dir}/seg_%05d.m4s"));
    args.push(format!("{dir}/index.m3u8"));
    args
}

/// ffmpeg arguments for the HLS audio rendition: `audio/index.m3u8` and its segments.
#[must_use]
pub fn audio_hls_args(source: &str) -> Vec<String> {
    let mut args = ffmpeg_base(source);
    args.extend(strings(&[
        "-map",
        "0:a:0",
        "-vn",
        "-c:a",
        "aac",
        "-profile:a",
        "aac_low",
        "-ar",
        "48000",
        "-ac",
        "1",
        "-b:a",
        "96k",
    ]));
    args.extend(hls_output("audio"));
    args
}

/// ffmpeg arguments for the thumbnail sprites `thumbs/sprite_%03d.jpg`.
#[must_use]
pub fn thumbs_args(source: &str) -> Vec<String> {
    let mut args = ffmpeg_base(source);
    args.extend(strings(&[
        "-map",
        "0:v:0",
        "-an",
        "-vf",
        "fps=1/10,scale=160:90:force_original_aspect_ratio=decrease,pad=160:90:(ow-iw)/2:(oh-ih)/2,tile=10x10",
        "-q:v",
        "5",
        "-f",
        "image2",
        "thumbs/sprite_%03d.jpg",
    ]));
    args
}

/// ffmpeg arguments for the 8 kHz mono s16le PCM `peaks.pcm`.
#[must_use]
pub fn peaks_args(source: &str) -> Vec<String> {
    let mut args = ffmpeg_base(source);
    args.extend(strings(&[
        "-map",
        "0:a:0",
        "-vn",
        "-ac",
        "1",
        "-ar",
        "8000",
        "-f",
        "s16le",
        "peaks.pcm",
    ]));
    args
}

/// The RFC 6381 string of an H.264 stream, e.g. `avc1.640028`.
#[must_use]
pub fn avc1_codec(profile: Option<&str>, level: Option<u32>) -> String {
    let idc = match profile.map(str::to_ascii_lowercase).as_deref() {
        Some("baseline" | "constrained baseline") => 0x42,
        Some("main") => 0x4d,
        Some("extended") => 0x58,
        _ => 0x64,
    };
    format!("avc1.{idc:02x}00{:02x}", level.unwrap_or(40).min(255))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h264(width: u32, height: u32, cfr: bool, gop: Option<f64>) -> VideoInfo {
        VideoInfo {
            codec: "h264".to_owned(),
            profile: Some("High".to_owned()),
            level: Some(40),
            width,
            height,
            pix_fmt: Some("yuv420p".to_owned()),
            cfr,
            max_gop_s: gop,
        }
    }

    fn has(args: &[String], pair: [&str; 2]) -> bool {
        args.windows(2).any(|w| w[0] == pair[0] && w[1] == pair[1])
    }

    #[test]
    fn profile_remuxes_h264_cfr_short_gop() {
        let v = h264(1920, 1080, true, Some(2.0));
        assert_eq!(video_mode(&v), VideoMode::Remux);
        let args = video_hls_args("source.bin", VideoMode::Remux);
        assert!(has(&args, ["-c:v", "copy"]));
        assert!(has(&args, ["-i", "source.bin"]));
        assert!(args.contains(&"-an".to_owned()));
        assert!(!args.contains(&"libx264".to_owned()));
        assert!(has(&args, ["-f", "hls"]));
        assert!(has(&args, ["-hls_segment_type", "fmp4"]));
        assert!(has(&args, ["-hls_time", "6"]));
        assert!(has(&args, ["-hls_playlist_type", "vod"]));
        assert!(has(&args, ["-hls_flags", "independent_segments"]));
        assert_eq!(args.last().unwrap(), "video/index.m3u8");
        // Exactly four seconds is still fine.
        assert_eq!(
            video_mode(&h264(1280, 720, true, Some(4.0))),
            VideoMode::Remux
        );
    }

    #[test]
    fn profile_transcodes_vfr_or_long_gop_or_non_h264() {
        let mut vp9 = h264(1280, 720, true, Some(2.0));
        vp9.codec = "vp9".to_owned();
        let mut hevc = h264(1280, 720, true, Some(2.0));
        hevc.codec = "hevc".to_owned();
        let mut ten_bit = h264(1280, 720, true, Some(2.0));
        ten_bit.pix_fmt = Some("yuv420p10le".to_owned());
        for (why, v) in [
            ("vfr", h264(1280, 720, false, Some(2.0))),
            ("long gop", h264(1280, 720, true, Some(10.0))),
            ("unknown gop", h264(1280, 720, true, None)),
            ("vp9", vp9),
            ("hevc", hevc),
            ("10-bit", ten_bit),
        ] {
            assert_eq!(video_mode(&v), VideoMode::Transcode, "{why}");
        }
        let args = video_hls_args("source.bin", VideoMode::Transcode);
        for pair in [
            ["-c:v", "libx264"],
            ["-preset", "veryfast"],
            ["-profile:v", "high"],
            ["-crf", "23"],
            ["-maxrate", "2500k"],
            ["-bufsize", "5000k"],
            ["-pix_fmt", "yuv420p"],
            ["-force_key_frames", "expr:gte(t,n_forced*2)"],
        ] {
            assert!(has(&args, pair), "{pair:?} in {args:?}");
        }
        assert!(!has(&args, ["-c:v", "copy"]));
    }

    #[test]
    fn profile_caps_1080p_without_upscaling() {
        assert_eq!(target_height(2160), 1080);
        assert_eq!(target_height(1080), 1080);
        assert_eq!(target_height(720), 720);
        assert_eq!(target_height(240), 240);
        // Taller than 1080 cannot be copied.
        assert_eq!(
            video_mode(&h264(3840, 2160, true, Some(2.0))),
            VideoMode::Transcode
        );
        // The filter itself never upscales: min(1080, input height), even width.
        let args = video_hls_args("source.bin", VideoMode::Transcode);
        assert!(has(&args, ["-vf", "scale=-2:min(1080\\,ih)"]), "{args:?}");
    }

    #[test]
    fn audio_thumbs_and_peaks_follow_the_profile() {
        let a = audio_hls_args("source.bin");
        for pair in [
            ["-c:a", "aac"],
            ["-profile:a", "aac_low"],
            ["-ar", "48000"],
            ["-ac", "1"],
            ["-b:a", "96k"],
        ] {
            assert!(has(&a, pair), "{pair:?}");
        }
        assert!(a.contains(&"-vn".to_owned()));
        assert_eq!(a.last().unwrap(), "audio/index.m3u8");

        let t = thumbs_args("source.bin");
        let vf = t.iter().position(|x| x == "-vf").unwrap();
        assert!(
            t[vf + 1].starts_with("fps=1/10,scale=160:90"),
            "{}",
            t[vf + 1]
        );
        assert!(t[vf + 1].ends_with("tile=10x10"));
        assert_eq!(t.last().unwrap(), "thumbs/sprite_%03d.jpg");

        let p = peaks_args("source.bin");
        assert!(has(&p, ["-ac", "1"]) && has(&p, ["-ar", "8000"]) && has(&p, ["-f", "s16le"]));
        assert_eq!(p.last().unwrap(), "peaks.pcm");
        // Every vector is quiet and never reads stdin, and nothing needs a shell.
        for args in [&a, &t, &p] {
            assert!(has(args, ["-loglevel", "error"]));
            assert!(args.contains(&"-nostdin".to_owned()));
        }
    }

    #[test]
    fn parses_the_probe_documents() {
        let streams = br#"{"streams":[
            {"codec_type":"video","codec_name":"h264","profile":"High","level":40,
             "width":1280,"height":720,"pix_fmt":"yuv420p",
             "r_frame_rate":"25/1","avg_frame_rate":"25/1"},
            {"codec_type":"audio","codec_name":"aac"}],
            "format":{"duration":"12.040000"}}"#;
        let keyframes = br#"{"packets":[
            {"pts_time":"0.000000","flags":"K_"},{"pts_time":"0.040000","flags":"__"},
            {"pts_time":"2.000000","flags":"K_"},{"pts_time":"4.000000","flags":"K_"},
            {"pts_time":"6.000000","flags":"K_"},{"pts_time":"8.000000","flags":"K_"},
            {"pts_time":"10.000000","flags":"K_"}]}"#;
        let info = parse_source(streams, keyframes).unwrap();
        assert_eq!(info.duration_ms, 12_040);
        let v = info.video.unwrap();
        assert_eq!((v.codec.as_str(), v.width, v.height), ("h264", 1280, 720));
        assert!(v.cfr);
        assert_eq!(v.level, Some(40));
        // Gaps are 2 s each, and the 2.04 s tail after the last keyframe counts too.
        assert!(
            (v.max_gop_s.unwrap() - 2.04).abs() < 0.01,
            "{:?}",
            v.max_gop_s
        );
        assert_eq!(info.audio.unwrap().codec, "aac");

        // A variable rate: the declared rate and the average disagree.
        let vfr = br#"{"streams":[{"codec_type":"video","codec_name":"h264","width":640,
            "height":360,"r_frame_rate":"60/1","avg_frame_rate":"41000/1000"}],
            "format":{"duration":"5.0"}}"#;
        let info = parse_source(vfr, br#"{"packets":[]}"#).unwrap();
        let v = info.video.unwrap();
        assert!(!v.cfr);
        assert!(info.audio.is_none());
        // No keyframes at all: unknown, which the profile treats as long.
        assert_eq!(v.max_gop_s, None);

        assert!(parse_source(b"not json", b"{}").is_err());
        assert!(parse_source(br#"{"streams":[],"format":{"duration":"1"}}"#, b"{}").is_err());
        assert_eq!(
            parse_duration_ms(br#"{"format":{"duration":"11.9999"}}"#).unwrap(),
            12_000
        );
        assert!(parse_duration_ms(br#"{"format":{}}"#).is_err());
    }

    #[test]
    fn avc1_strings() {
        assert_eq!(avc1_codec(Some("High"), Some(40)), "avc1.640028");
        assert_eq!(avc1_codec(Some("Main"), Some(31)), "avc1.4d001f");
        assert_eq!(
            avc1_codec(Some("Constrained Baseline"), Some(30)),
            "avc1.42001e"
        );
        assert_eq!(avc1_codec(None, None), "avc1.640028");
    }
}
