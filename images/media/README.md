# wrapt-media image

The ffmpeg layer used to package recordings (ADR-0014): `ffmpeg` and `ffprobe` run from this image, one throwaway container per tool run. Build once with `docker build -t wrapt-media:dev images/media`. The Dockerfile explains the pins.

## Licences and notices

This image is **not published**. It is a local tool image that no workflow pushes ("no prebuilt image", OS1c-3); it gets no notice files or source bundle, and a guard in `dev/licences/image-sources.mjs` fails if `release.yml` ever pushes it. Do not publish it without extending that mechanism.: **do not publish this image before OS1c-3 is done.**

- **Base and distribution:** `debian:trixie-slim` (Debian 13), pinned by digest.
- **GPL and LGPL components actually installed:** the Debian base utilities, and `ffmpeg=7:7.1.6-0+deb13u1` with its library dependencies. Debian builds ffmpeg with libx264, so the binary is GPL-2+ (libavcodec and the other libraries are LGPL-2.1+). The package is unmodified and the pin matches `images/harness`.
- **Where notices live:** `/usr/share/doc/<package>/copyright` inside the image. The image carries no Wrapt binary and no `THIRD_PARTY_NOTICES.md` yet; copying notice files in and delivering the Debian source package of the pinned version are OS1c-3.
