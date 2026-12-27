# HLS fixture

A 12 second, 320x180, 15 fps clip (`testsrc2` and a 440 Hz `sine`) packaged as HLS v7 with fMP4
segments of 2 s, H.264 video and AAC audio in a separate audio group, like the backend's output
(ADR-0041). `captions.vtt` (with `<v Name>` voice spans), `timeline.json`, `thumbs.vtt` (with its
sprite) and `peaks.json` (audiowaveform v2, 200 pixels, computed from 8 kHz PCM) sit next to it.
All people in it are fictional.

Generated once with ffmpeg 7.1 inside the pinned media image (`images/media`), no network:

```sh
docker build -t wrapt-media:fixture images/media
D=packages/media/src/player/__fixtures__/hls
mkdir -p $D/video $D/audio $D/thumbs
docker run --rm --network none --user "$(id -u):$(id -g)" -v "$PWD/$D":/out wrapt-media:fixture \
  ffmpeg -hide_banner -y \
  -f lavfi -i "testsrc2=size=320x180:rate=15:duration=12" -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=12" \
  -map 0:v -map 1:a -c:v libx264 -preset veryfast -crf 30 -g 30 -keyint_min 30 -sc_threshold 0 -pix_fmt yuv420p \
  -c:a aac -b:a 48k -ac 1 \
  -f hls -hls_time 2 -hls_playlist_type vod -hls_segment_type fmp4 -master_pl_name master.m3u8 \
  -var_stream_map "v:0,agroup:aud,name:video a:0,agroup:aud,name:audio,default:yes" \
  -hls_fmp4_init_filename init.mp4 -hls_segment_filename "/out/%v/seg_%03d.m4s" "/out/%v/index.m3u8"
# the thumbnail sprite: one 160x90 tile every 10 s
docker run --rm --network none --user "$(id -u):$(id -g)" -v "$PWD/$D":/out wrapt-media:fixture \
  ffmpeg -hide_banner -y -i /out/video/index.m3u8 -vf "fps=1/10,scale=160:90,tile=10x10" -frames:v 1 -q:v 5 /out/thumbs/sprite_001.jpg
docker rmi wrapt-media:fixture
```

`peaks.json`: the 8 kHz mono s16le PCM of `aevalsrc=0.9*sin(2*PI*220*t)*abs(sin(2*PI*1.3*t))*abs(sin(2*PI*0.37*t+1)):s=8000:d=12` summarised into
min/max pairs per pixel, as `crates/services/files/impl/src/media/peaks.rs` does.
`apps/web/public/mock-media/` holds a copy for the web app's mock mode.
