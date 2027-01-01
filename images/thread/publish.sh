#!/usr/bin/env bash
# publish.sh <folder> <image> <version>: the only step of thread-image.yml that writes to a registry.
#   <folder>/image-<arch>.tar   the image for each processor, as it was built, tested and scanned
#   <folder>/image-<arch>.id    the id that Docker gave it when it was tested
#   <folder>/image-source.tar   the source image
# Before it writes anything it refuses an archive that is not the image that was tested, and a version that exists.
# Then it pushes the source, the images by digest, and last the version. Nothing with a version lacks its source.
# Needs skopeo, docker buildx, jq, and to be logged in.
set -euo pipefail

dir="${1:?usage: publish.sh <folder> <image> <version>}"
image="${2:?usage: publish.sh <folder> <image> <version>}"
version="${3:?usage: publish.sh <folder> <image> <version>}"
die() {
  echo "publish: $*; nothing was pushed" >&2
  exit 1
}

refs=()
digests=()
for arch in amd64 arm64; do
  archive="$dir/image-$arch.tar"
  tested="$(cat "$dir/image-$arch.id")"
  manifest="$(tar -xOf "$archive" index.json | jq -er 'if (.manifests | length) == 1 then .manifests[0].digest else error("expected one image") end')"
  config="$(tar -xOf "$archive" "blobs/${manifest/://}" | jq -er .config.digest)"
  # Docker's older image store names an image by its config, the newer one by its manifest.
  [ "$tested" = "$config" ] || [ "$tested" = "$manifest" ] \
    || die "image-$arch.tar is not the image that was tested ($tested), it has $config and $manifest"
  refs+=("$image@$manifest")
  digests+=("$manifest")
done
[ -s "$dir/image-source.tar" ] || die "there is no source image"

# A version is never filled a second time: computers that have it would keep the old image.
if answer="$(skopeo inspect --raw "docker://$image:$version" 2>&1)"; then
  die "$image:$version exists already"
elif ! grep -qiE 'manifest unknown|name unknown|not known to registry|denied|unauthorized' <<<"$answer"; then
  die "cannot see whether $image:$version exists: $answer"
fi

skopeo copy --all --preserve-digests --retry-times 3 "oci-archive:$dir/image-source.tar" "docker://$image:$version-source"
skopeo copy --preserve-digests --retry-times 3 "oci-archive:$dir/image-amd64.tar" "docker://$image@${digests[0]}"
skopeo copy --preserve-digests --retry-times 3 "oci-archive:$dir/image-arm64.tar" "docker://$image@${digests[1]}"
docker buildx imagetools create -t "$image:$version" "${refs[@]}"
digest="$(docker buildx imagetools inspect --format '{{.Manifest.Digest}}' "$image:$version")"
# shellcheck disable=SC2016 # the backticks are Markdown
{
  # Two settings with one name: each needs its section, or nothing reads it.
  line="thread_image = \"$image:$version@$digest\""
  echo "Published. For \`config/default.toml\`:"
  printf '```toml\n[threads.pairing]\n%s\n```\n' "$line"
  echo "The Lima VM on a Mac has a setting of its own. Add it only when a release is to set up such a VM: a server built from source then takes this image too, and no longer builds its own."
  printf '```toml\n[runners.lima]\n%s\n```\n' "$line"
} | tee -a "${GITHUB_STEP_SUMMARY:-/dev/null}"
