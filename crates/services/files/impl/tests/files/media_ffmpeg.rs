//! The real toolchain (CC3 plan D1, G1): ffprobe and ffmpeg from the pinned `wrapt-media`
//! image, run through the `Docker` toolchain, on a 12-second fixture that is generated inside
//! the container (`testsrc2` + `sine`); no media file is committed.
//!
//! Opt-in: set `WRAPT_TEST_MEDIA_IMAGE` to a built image (`docker build -t wrapt-media:test
//! images/media`). Without it the tests skip with a message, and they panic when `CI` is set
//! (a CI job without the image must not pass green), like the Garage tests. Needs
//! `WRAPT_TEST_DATABASE_URL` for the packaging test.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stderr)]

use crate::support;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use support::media::{draft, ingest_bytes, keys_under};
use support::service::World;
use wrapt_files::media::profile::{self, VideoMode};
use wrapt_files::media::{DockerToolchain, MediaToolchain, Tool};

const TIMEOUT: Duration = Duration::from_secs(600);

/// The image name, or `None` (skipped) when it is not given. Panics under `CI`.
fn image() -> Option<String> {
    let image = std::env::var("WRAPT_TEST_MEDIA_IMAGE")
        .ok()
        .filter(|v| !v.is_empty());
    if image.is_none() {
        assert!(
            std::env::var_os("CI").is_none(),
            "WRAPT_TEST_MEDIA_IMAGE is not set but CI is: the real ffmpeg tests must run in CI"
        );
        eprintln!("skipping: WRAPT_TEST_MEDIA_IMAGE is not set");
    }
    image
}

fn toolchain(image: &str) -> Arc<DockerToolchain> {
    Arc::new(DockerToolchain::new("docker", Some(image.to_owned())))
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

/// Generates `fixture.mp4` in `dir`, inside the container: 12 s of 25 fps 640x360 test video
/// with a keyframe every `gop` frames, and a 440 Hz sine.
async fn generate(tc: &DockerToolchain, dir: &Path, gop: &str) -> Vec<u8> {
    generate_with(tc, dir, gop, "libx264").await
}

/// As [`generate`], with the video encoder `codec` (`mpeg4` makes a non-H.264 source).
async fn generate_with(tc: &DockerToolchain, dir: &Path, gop: &str, codec: &str) -> Vec<u8> {
    tc.run(
        Tool::Ffmpeg,
        dir,
        &args(&[
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=25",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000",
            "-t",
            "12",
            "-c:v",
            codec,
            "-g",
            gop,
            "-keyint_min",
            gop,
            "-sc_threshold",
            "0",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
            "fixture.mp4",
        ]),
        TIMEOUT,
    )
    .await
    .expect("generate the fixture");
    std::fs::read(dir.join("fixture.mp4")).unwrap()
}

#[tokio::test]
async fn real_ffprobe_reports_source_streams() {
    let Some(image) = image() else { return };
    let tc = toolchain(&image);
    assert!(tc.status().available);
    let dir = tempfile::tempdir().unwrap();
    generate(&tc, dir.path(), "50").await;

    let streams = tc
        .run(
            Tool::Ffprobe,
            dir.path(),
            &profile::probe_args("fixture.mp4"),
            TIMEOUT,
        )
        .await
        .unwrap();
    let keyframes = tc
        .run(
            Tool::Ffprobe,
            dir.path(),
            &profile::keyframe_args("fixture.mp4"),
            TIMEOUT,
        )
        .await
        .unwrap();
    let info = profile::parse_source(&streams.stdout, &keyframes.stdout).unwrap();
    assert!(
        info.duration_ms.abs_diff(12_000) <= 1000,
        "{}",
        info.duration_ms
    );
    let video = info.video.unwrap();
    assert_eq!(
        (video.codec.as_str(), video.width, video.height),
        ("h264", 640, 360)
    );
    assert!(video.cfr);
    assert!(video.max_gop_s.unwrap() <= 2.5, "{:?}", video.max_gop_s);
    assert_eq!(video.pix_fmt.as_deref(), Some("yuv420p"));
    assert_eq!(info.audio.unwrap().codec, "aac");
    assert_eq!(profile::video_mode(&video), VideoMode::Remux);

    // A long GOP makes the same source a transcode.
    let dir = tempfile::tempdir().unwrap();
    generate(&tc, dir.path(), "250").await;
    let streams = tc
        .run(
            Tool::Ffprobe,
            dir.path(),
            &profile::probe_args("fixture.mp4"),
            TIMEOUT,
        )
        .await
        .unwrap();
    let keyframes = tc
        .run(
            Tool::Ffprobe,
            dir.path(),
            &profile::keyframe_args("fixture.mp4"),
            TIMEOUT,
        )
        .await
        .unwrap();
    let video = profile::parse_source(&streams.stdout, &keyframes.stdout)
        .unwrap()
        .video
        .unwrap();
    assert_eq!(profile::video_mode(&video), VideoMode::Transcode);
}

#[tokio::test]
async fn real_ffprobe_failure_is_a_failed_run_not_a_panic() {
    let Some(image) = image() else { return };
    let tc = toolchain(&image);
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("junk.bin"), b"not media at all").unwrap();
    let err = tc
        .run(
            Tool::Ffprobe,
            dir.path(),
            &profile::probe_args("junk.bin"),
            TIMEOUT,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, wrapt_files::media::ToolchainError::Failed { .. }),
        "{err}"
    );
    // A missing image is unavailable, and nothing is pulled.
    let missing = DockerToolchain::new("docker", Some("wrapt-media:does-not-exist".to_owned()));
    let err = missing
        .run(
            Tool::Ffprobe,
            dir.path(),
            &profile::probe_args("junk.bin"),
            TIMEOUT,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, wrapt_files::media::ToolchainError::Unavailable(_)),
        "{err}"
    );
}

async fn package_fixture(image: &str, gop: &str) -> (World, wrapt_files_api::PackagedMedia) {
    package_fixture_with(image, gop, "libx264").await
}

async fn package_fixture_with(
    image: &str,
    gop: &str,
    codec: &str,
) -> (World, wrapt_files_api::PackagedMedia) {
    let tc = toolchain(image);
    let dir = tempfile::tempdir().unwrap();
    let bytes = generate_with(&tc, dir.path(), gop, codec).await;
    let w = World::memory_media(tc, |_| {}).await;
    let owner = w.task().await;
    let source = ingest_bytes(&w, &owner, "r1-g1", bytes).await;
    let bundle = w
        .svc
        .package_media(&w.system_cx(), draft(&owner, &source, "r1-g1"))
        .await
        .unwrap();
    (w, bundle)
}

fn object(w: &World, bundle: &wrapt_files_api::PackagedMedia, rel: &str) -> Vec<u8> {
    w.memory_store()
        .get_object(&w.config.media_bucket(), &format!("{}{rel}", bundle.prefix))
        .unwrap_or_else(|| panic!("{rel} was not uploaded"))
}

#[tokio::test]
async fn real_ffmpeg_packages_generated_fixture() {
    let Some(image) = image() else { return };
    let (w, bundle) = package_fixture(&image, "50").await;

    assert!(
        bundle.probe.duration_ms.abs_diff(12_000) <= 1000,
        "{:?}",
        bundle.probe
    );
    assert!(bundle.probe.remuxed, "a 2-second GOP is copied");
    assert!(bundle.segments > 0);
    assert!(bundle.has_thumbnails && bundle.has_peaks);
    assert_eq!(
        (bundle.probe.width, bundle.probe.height),
        (Some(640), Some(360))
    );

    // Every playlist parses, its segments are there, and its duration is the source's.
    let master = String::from_utf8(object(&w, &bundle, "master.m3u8")).unwrap();
    assert!(master.contains("#EXT-X-VERSION:7") && master.contains("URI=\"audio/index.m3u8\""));
    for dir in ["video", "audio"] {
        let text = String::from_utf8(object(&w, &bundle, &format!("{dir}/index.m3u8"))).unwrap();
        let list = wrapt_files::media::playlist::parse_media_playlist(&text).unwrap();
        assert!(!list.segments.is_empty(), "{dir}");
        assert!(
            list.total_ms().abs_diff(12_000) <= 1000,
            "{dir}: {}",
            list.total_ms()
        );
        assert_eq!(list.version, 7, "{dir}");
        for uri in list
            .map_uri
            .iter()
            .chain(list.segments.iter().map(|s| &s.uri))
        {
            assert!(
                !object(&w, &bundle, &format!("{dir}/{uri}")).is_empty(),
                "{dir}/{uri}"
            );
        }
    }
    // The sprite is a JPEG, the cues cover the 12 seconds, the peaks are about 2,000 wide.
    assert_eq!(
        &object(&w, &bundle, "thumbs/sprite_001.jpg")[..2],
        [0xff, 0xd8]
    );
    let vtt = String::from_utf8(object(&w, &bundle, "thumbs.vtt")).unwrap();
    assert_eq!(vtt.matches("-->").count(), 2);
    let peaks: serde_json::Value =
        serde_json::from_slice(&object(&w, &bundle, "peaks.json")).unwrap();
    assert_eq!(peaks["version"], 2);
    let length = peaks["length"].as_u64().unwrap();
    assert!((1500..=2000).contains(&length), "{length}");
    assert_eq!(peaks["data"].as_array().unwrap().len() as u64, length * 2);
    // Nothing of the scratch space leaked into the bundle.
    assert!(
        keys_under(&w, &bundle.prefix)
            .iter()
            .all(|k| !k.contains("source.bin") && !k.ends_with(".pcm"))
    );
}

#[tokio::test]
async fn real_ffmpeg_transcodes_a_long_gop_fixture() {
    let Some(image) = image() else { return };
    let (w, bundle) = package_fixture(&image, "250").await;
    assert!(!bundle.probe.remuxed, "a 10-second GOP is transcoded");
    assert!(bundle.probe.duration_ms.abs_diff(12_000) <= 1000);
    assert!(bundle.segments > 0);
    let text = String::from_utf8(object(&w, &bundle, "video/index.m3u8")).unwrap();
    let list = wrapt_files::media::playlist::parse_media_playlist(&text).unwrap();
    assert!(list.total_ms().abs_diff(12_000) <= 1000);
}

#[tokio::test]
async fn real_ffmpeg_master_codec_matches_the_output_of_a_non_h264_source() {
    let Some(image) = image() else { return };
    // MPEG-4 Part 2 cannot be copied into HLS: it is transcoded to H.264.
    let (w, bundle) = package_fixture_with(&image, "50", "mpeg4").await;
    assert!(!bundle.probe.remuxed);
    assert_eq!(bundle.probe.video_codec.as_deref(), Some("mpeg4"));
    let master = String::from_utf8(object(&w, &bundle, "master.m3u8")).unwrap();

    // What ffprobe says about the packaged video is what the master playlist advertises.
    let dir = tempfile::tempdir().unwrap();
    for rel in ["video/index.m3u8", "video/init.mp4"] {
        let path = dir.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, object(&w, &bundle, rel)).unwrap();
    }
    let list = wrapt_files::media::playlist::parse_media_playlist(
        &String::from_utf8(object(&w, &bundle, "video/index.m3u8")).unwrap(),
    )
    .unwrap();
    for segment in &list.segments {
        let rel = format!("video/{}", segment.uri);
        std::fs::write(dir.path().join(&rel), object(&w, &bundle, &rel)).unwrap();
    }
    let tc = toolchain(&image);
    let out = tc
        .run(
            Tool::Ffprobe,
            dir.path(),
            &profile::output_video_args("video/index.m3u8"),
            TIMEOUT,
        )
        .await
        .unwrap();
    let (output_profile, output_level) =
        profile::parse_output_video(&out.stdout).expect("the packaged video is H.264");
    assert_eq!(output_profile.as_deref(), Some("High"));
    let expected = profile::avc1_codec(output_profile.as_deref(), output_level);
    assert!(
        master.contains(&format!("CODECS=\"{expected}")),
        "{expected} in {master}"
    );
}
