#!/usr/bin/env bash
#
# Record the Blood example at examples/blood/blood.gif.
#
# The scene is a real Blood program: this builds the Rust bridge, links it into
# `examples/blood` with the Blood compiler, and records the resulting binary
# under VHS in Blood's own colors (blood-lang.org's near-black ground), so the
# recording cannot drift from the example.
#
# Requirements: blood (https://github.com/anomalyco/blood) and vhs (with ttyd
# and ffmpeg) on PATH. Run from anywhere:
#   scripts/gen-blood-demo.sh

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${repo_root}"

for tool in blood vhs; do
  if ! command -v "${tool}" >/dev/null 2>&1; then
    echo "error: ${tool} not found on PATH (see examples/blood/README.md)" >&2
    exit 1
  fi
done

target_dir="${CARGO_TARGET_DIR:-${repo_root}/target}"
echo "Building the tuika bridge…"
cargo build -q --release -p tuika-blood-bridge

# The binary runs from a neutral directory so the recording host's paths stay
# out of the capture.
stage="/tmp/tuika"
mkdir -p "${stage}"
echo "Building the Blood program…"
(cd examples/blood && LIBRARY_PATH="${target_dir}/release" blood build -o "${stage}/blood-demo")

work_dir="$(mktemp -d)"
trap 'rm -rf "${work_dir}" "${stage}/blood-demo"' EXIT
tape="${work_dir}/blood.tape"
out="${repo_root}/examples/blood/blood.gif"
rm -f "${out}"

# About 96×20 cells at twice the 880 px embed width. The window background is
# the example's ground, so the padding disappears into it.
cat >"${tape}" <<EOF
Output "${out}"

Set Shell bash
Set FontSize 28
Set CursorBlink false
Set Width 1760
Set Height 820
Set Padding 30
Set WindowBar Colorful
Set Theme { "background": "#0a0a0a", "foreground": "#f2f2f2" }
Set Framerate 24

Hide
Type "cd ${stage} && clear && TERM=xterm-256color ./blood-demo --slow"
Enter
Sleep 300ms
Show
Sleep 3s
Space
Sleep 1500ms
Space
Sleep 5500ms
Type "r"
Sleep 2500ms
EOF

echo "Recording examples/blood/blood.gif…"
env -u NO_COLOR vhs "${tape}"

# vhs can exit 0 without writing anything; refuse to leave that unnoticed.
if [[ ! -s "${out}" ]]; then
  echo "error: vhs did not write ${out}" >&2
  exit 1
fi
echo "Done. Wrote examples/blood/blood.gif ($(du -h "${out}" | cut -f1))."
