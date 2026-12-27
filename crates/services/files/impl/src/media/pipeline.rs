//! The packaging pipeline (CC3 plan D3): given a work directory that holds `source.bin`, probe
//! it, make the HLS renditions, thumbnails and peaks with the toolchain, verify them, and write
//! `thumbs.vtt`, `peaks.json` and `master.m3u8`. Nothing here touches the store or the database.

use std::path::{Path, PathBuf};
use std::time::Duration;

use wrapt_files_api::MediaProbe;

use super::peaks::{TARGET_PIXELS, peaks_from_pcm};
use super::playlist::{MasterSpec, VideoStream, master_playlist, parse_media_playlist};
use super::profile::{
    self, SourceInfo, VideoMode, avc1_codec, output_video_args, parse_duration_ms,
    parse_output_video, parse_source, target_height,
};
use super::thumbs::{sprite_count, sprite_name, thumb_count, thumbs_vtt};
use super::toolchain::{MediaToolchain, Tool, ToolchainError};
use super::verify::{OutputCheck, verify};

/// The name of the source inside the work directory.
pub const SOURCE: &str = "source.bin";
/// The master playlist; uploaded last.
pub const MASTER: &str = "master.m3u8";
const PCM: &str = "peaks.pcm";

/// Why the pipeline stopped.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PipelineError {
    /// The toolchain cannot run at all.
    #[error("the media toolchain is unavailable: {0}")]
    Unavailable(String),
    /// The source is not media the profile can read.
    #[error("the source is not usable media: {0}")]
    Unreadable(String),
    /// A tool failed, or an output did not verify.
    #[error("{0}")]
    Failed(String),
}

fn tool_error(e: ToolchainError) -> PipelineError {
    match e {
        ToolchainError::Unavailable(why) => PipelineError::Unavailable(why),
        other => PipelineError::Failed(other.to_string()),
    }
}

fn io_error(what: &str, e: &std::io::Error) -> PipelineError {
    PipelineError::Failed(format!("{what}: {}", e.kind()))
}

/// What the pipeline produced in the work directory.
#[derive(Debug, Clone)]
pub struct Built {
    /// Every file to upload except [`MASTER`], as sorted paths relative to the work directory.
    pub files: Vec<String>,
    /// What the packaging learned.
    pub probe: MediaProbe,
    /// Segments of the video and audio playlists together.
    pub segments: u32,
    /// `thumbs.vtt` and the sprites exist.
    pub has_thumbnails: bool,
    /// `peaks.json` exists.
    pub has_peaks: bool,
}

struct Ctx<'a> {
    toolchain: &'a dyn MediaToolchain,
    dir: &'a Path,
    timeout: Duration,
}

impl Ctx<'_> {
    async fn run(&self, tool: Tool, args: &[String]) -> Result<Vec<u8>, PipelineError> {
        self.toolchain
            .run(tool, self.dir, args, self.timeout)
            .await
            .map(|o| o.stdout)
            .map_err(tool_error)
    }

    async fn mkdir(&self, name: &str) -> Result<(), PipelineError> {
        tokio::fs::create_dir_all(self.dir.join(name))
            .await
            .map_err(|e| io_error("creating an output directory", &e))
    }

    async fn write(&self, rel: &str, bytes: &[u8]) -> Result<(), PipelineError> {
        tokio::fs::write(self.dir.join(rel), bytes)
            .await
            .map_err(|e| io_error("writing an output", &e))
    }

    /// Probes and parses a rendition playlist.
    async fn check(
        &self,
        name: &'static str,
        playlist: &str,
    ) -> Result<OutputCheck, PipelineError> {
        let text = tokio::fs::read_to_string(self.dir.join(playlist))
            .await
            .map_err(|e| io_error("reading a playlist", &e))?;
        let parsed = parse_media_playlist(&text)
            .map_err(|e| PipelineError::Failed(format!("{name}: {e}")))?;
        let out = self
            .run(Tool::Ffprobe, &profile::output_probe_args(playlist))
            .await?;
        let probed_ms =
            parse_duration_ms(&out).map_err(|e| PipelineError::Failed(format!("{name}: {e}")))?;
        Ok(OutputCheck {
            name,
            probed_ms,
            playlist: parsed,
        })
    }

    async fn dir_bytes(&self, name: &str) -> u64 {
        let mut total = 0;
        if let Ok(mut entries) = tokio::fs::read_dir(self.dir.join(name)).await {
            while let Ok(Some(entry)) = entries.next_entry().await {
                if let Ok(meta) = entry.metadata().await {
                    total += meta.len();
                }
            }
        }
        total
    }
}

fn even(value: f64) -> u32 {
    let rounded = value.round() as u32;
    (rounded + rounded % 2).max(2)
}

/// Runs the whole profile in `dir`.
///
/// # Errors
/// [`PipelineError::Unavailable`] when the toolchain cannot run, [`PipelineError::Unreadable`]
/// when the source has no usable stream, [`PipelineError::Failed`] for a failed tool or a failed
/// verification.
pub async fn build(
    toolchain: &dyn MediaToolchain,
    dir: &Path,
    timeout: Duration,
) -> Result<Built, PipelineError> {
    let cx = Ctx {
        toolchain,
        dir,
        timeout,
    };
    let streams = cx.run(Tool::Ffprobe, &profile::probe_args(SOURCE)).await?;
    let keyframes = cx
        .run(Tool::Ffprobe, &profile::keyframe_args(SOURCE))
        .await?;
    let source: SourceInfo =
        parse_source(&streams, &keyframes).map_err(|e| PipelineError::Unreadable(e.to_string()))?;

    let mut checks = Vec::new();
    let mut master = MasterSpec::default();
    let mut remuxed = false;
    let mut size = (None, None);
    let mut has_thumbnails = false;
    let mut has_peaks = false;

    if let Some(video) = &source.video {
        cx.mkdir("video").await?;
        cx.mkdir("thumbs").await?;
        let mode = profile::video_mode(video);
        remuxed = mode == VideoMode::Remux;
        cx.run(Tool::Ffmpeg, &profile::video_hls_args(SOURCE, mode))
            .await?;
        cx.run(Tool::Ffmpeg, &profile::thumbs_args(SOURCE)).await?;
        for n in 1..=sprite_count(thumb_count(source.duration_ms)) {
            if !dir.join(sprite_name(n)).is_file() {
                return Err(PipelineError::Failed(format!(
                    "the thumbnail sprite {n} was not written"
                )));
            }
        }
        cx.write("thumbs.vtt", thumbs_vtt(source.duration_ms).as_bytes())
            .await?;
        has_thumbnails = true;
        checks.push(cx.check("video", "video/index.m3u8").await?);

        // The codec string describes the packaged stream, not the source: a transcode is High
        // profile H.264 at whatever level the encoder chose, and a remux keeps the source's.
        let probed = cx
            .run(Tool::Ffprobe, &output_video_args("video/index.m3u8"))
            .await?;
        let (out_profile, out_level) = parse_output_video(&probed).unwrap_or_else(|| {
            if remuxed {
                (video.profile.clone(), video.level)
            } else {
                (None, None)
            }
        });

        let out_h = target_height(video.height);
        let out_w = if out_h == video.height {
            video.width
        } else {
            even(f64::from(video.width) * f64::from(out_h) / f64::from(video.height.max(1)))
        };
        size = (Some(out_w), Some(out_h));
        let seconds = (source.duration_ms as f64 / 1000.0).max(1.0);
        let measured = (cx.dir_bytes("video").await as f64 * 8.0 / seconds).ceil() as u64;
        master.video = Some(VideoStream {
            bandwidth: measured.max(100_000),
            width: out_w,
            height: out_h,
            codecs: avc1_codec(out_profile.as_deref(), out_level),
        });
    }

    if source.audio.is_some() {
        cx.mkdir("audio").await?;
        cx.run(Tool::Ffmpeg, &profile::audio_hls_args(SOURCE))
            .await?;
        checks.push(cx.check("audio", "audio/index.m3u8").await?);
        master.audio_bandwidth = Some(96_000);

        cx.run(Tool::Ffmpeg, &profile::peaks_args(SOURCE)).await?;
        let pcm = tokio::fs::read(dir.join(PCM))
            .await
            .map_err(|e| io_error("reading the PCM", &e))?;
        let peaks = peaks_from_pcm(&pcm, 8000, TARGET_PIXELS);
        cx.write("peaks.json", peaks.to_json().as_bytes()).await?;
        tokio::fs::remove_file(dir.join(PCM))
            .await
            .map_err(|e| io_error("removing the PCM", &e))?;
        has_peaks = true;
    }

    verify(source.duration_ms, &checks).map_err(|e| PipelineError::Failed(e.to_string()))?;
    cx.write(MASTER, master_playlist(&master).as_bytes())
        .await?;

    let segments = checks
        .iter()
        .map(|c| u32::try_from(c.playlist.segments.len()).unwrap_or(u32::MAX))
        .sum();
    let mut files = list(dir).await?;
    files.retain(|f| f != SOURCE && f != MASTER && f != PCM);
    Ok(Built {
        files,
        probe: MediaProbe {
            duration_ms: source.duration_ms,
            has_video: source.video.is_some(),
            has_audio: source.audio.is_some(),
            width: size.0,
            height: size.1,
            video_codec: source.video.as_ref().map(|v| v.codec.clone()),
            audio_codec: source.audio.as_ref().map(|a| a.codec.clone()),
            remuxed,
        },
        segments,
        has_thumbnails,
        has_peaks,
    })
}

/// Every regular file under `root`, as sorted `/`-separated relative paths.
async fn list(root: &Path) -> Result<Vec<String>, PipelineError> {
    let mut out = Vec::new();
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries = tokio::fs::read_dir(&dir)
            .await
            .map_err(|e| io_error("listing the outputs", &e))?;
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|e| io_error("listing the outputs", &e))?
        {
            let path = entry.path();
            let kind = entry
                .file_type()
                .await
                .map_err(|e| io_error("listing the outputs", &e))?;
            if kind.is_dir() {
                stack.push(path);
            } else if kind.is_file()
                && let Ok(rel) = path.strip_prefix(root)
            {
                out.push(
                    rel.components()
                        .map(|c| c.as_os_str().to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join("/"),
                );
            }
        }
    }
    out.sort();
    Ok(out)
}
