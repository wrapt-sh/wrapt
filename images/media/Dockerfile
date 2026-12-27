# wrapt-media: the ffmpeg layer of the media image (ADR-0014, CC3 plan D1).
#
# Packaging runs `ffmpeg` and `ffprobe` from this image, one throwaway container per tool run
# (`[files.media] toolchain = "docker"`), with no network. Build it once:
#
#   docker build -t wrapt-media:dev images/media
#
# Everything is pinned: the base image by digest and the Debian ffmpeg package by exact version
# (7.1, with libx264). To update, pull the base again, read the new digest, look up the
# candidate with `apt-cache policy ffmpeg`, and change both lines in the same commit. A pinned
# package version leaves the Debian archive once a security update replaces it; then the build
# fails until the pin is moved, which is the point.
FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979

LABEL org.opencontainers.image.licenses="Apache-2.0"

RUN apt-get update \
 && apt-get install --yes --no-install-recommends ffmpeg=7:7.1.6-0+deb13u1 \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --no-create-home --shell /usr/sbin/nologin media

# The work directory is mounted here; the run overrides the user with the caller's uid.
WORKDIR /work
USER media:media
