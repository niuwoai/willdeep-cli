#!/usr/bin/env bash
set -euo pipefail

# Build from a minimal context, without mounting a checkout, home or Docker socket.
# LINUX_WILLDEEP_BIN may point to a previously built executable.
cd "$(dirname "$0")/.."
image="${DOCKER_IMAGE_TAG:-willdeep-fresh-setup-verify:local}"
base="${BASE_IMAGE:-rust:1.94.1-bookworm}"
context=$(mktemp -d)
trap 'rm -rf -- "$context"' EXIT
cp scripts/docker/{fresh-setup.Dockerfile,verify_fresh_setup_inside.py} "$context/"
if [[ -n "${LINUX_WILLDEEP_BIN:-}" ]]; then
  cp "$LINUX_WILLDEEP_BIN" "$context/willdeep"
else
  mkdir -p "$context/src"
  ruby -rfileutils -e '
    files = IO.popen(%w[git ls-files -z -- Cargo.toml Cargo.lock config.example.toml crates bench/agent-rsi docs/contracts docs/examples docs/fixtures docs/schemas], &:read)
    abort "Cannot enumerate sources" unless $?.success?
    files.split("\0").each do |path|
      next unless File.file?(path) && !File.symlink?(path)
      dest = File.join(ARGV.fetch(0), path)
      FileUtils.mkdir_p(File.dirname(dest))
      FileUtils.cp(path, dest)
    end
  ' "$context/src"
  if [[ ! -f web/dist/index.html ]]; then
    yarn --cwd web build
  fi
  mkdir -p "$context/src/web"
  cp -R web/dist "$context/src/web/"
  builder=$(docker create --cpus 3 --memory 5g --workdir /src \
    --entrypoint cargo -e CARGO_BUILD_JOBS=3 -e CARGO_PROFILE_DEV_DEBUG=0 \
    -e CARGO_TARGET_DIR=/tmp/target "${RUST_IMAGE:-$base}" \
    build --locked -p willdeep --bin willdeep)
  trap 'docker rm -f "$builder"; rm -rf -- "$context"' EXIT
  docker cp "$context/src/." "$builder:/src/"
  docker start -a "$builder"
  docker cp "$builder:/tmp/target/debug/willdeep" "$context/willdeep"
  docker rm "$builder"
  trap 'rm -rf -- "$context"' EXIT
  rm -rf -- "$context/src"
fi
chmod 755 "$context/willdeep"
docker build --network none --build-arg "BASE_IMAGE=$base" \
  -f "$context/fresh-setup.Dockerfile" -t "$image" "$context"
docker run --rm --network none --cpus 2 --memory 1g "$image"
