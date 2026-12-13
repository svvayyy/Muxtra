#!/bin/bash
# Builds one test image and runs every virtual-Mac test against it:
# rollback, two drives, unnamed install, startup disk, whole drive, locks.
# Then the first start of a ready-made image (test-first-start.sh).
#
#   [MUXTRA_TEST_KEY=~/.ssh/key] scripts/test-all-vm.sh [--image path/to/<name>.img]
#       [--ready-made path/to/ready-made.img] [--keep]
#
# Without --image, makes a throwaway project from the base starter (for a
# Mac without a T chip, which builds fastest) and builds it. The image
# accepts MUXTRA_TEST_KEY's public key (path + ".pub"); without one, a
# throwaway key is made for this run. With --image, MUXTRA_TEST_KEY must be
# a key that image accepts (or a default key of yours must be).
# Every test runs even if an earlier one fails; the summary lists each.
# Without --ready-made, it also builds the ready-made image for Macs without
# a T2 chip (`muxtra image build --family intel`), another 10 minutes.
# --keep leaves the throwaway project and image in place.
# Takes about 45 minutes on Apple Silicon, most of it the rollback test,
# where the Intel processor is emulated, and less where it is not (an
# Intel Mac or Linux with KVM; see vm-common.sh).
# Needs QEMU and Rust. Every virtual Mac is stopped when its test ends.

set -euo pipefail

here="$(cd "$(dirname "$0")/.." && pwd)"
image=""
ready=""
keep=0
while [ $# -gt 0 ]; do
  case "$1" in
    --image) image="${2:?--image needs a path}"; shift 2 ;;
    --ready-made) ready="${2:?--ready-made needs a path}"; shift 2 ;;
    --keep) keep=1; shift ;;
    *) echo "Usage: scripts/test-all-vm.sh [--image path/to/image.img] [--ready-made path/to/image.img] [--keep]" >&2; exit 2 ;;
  esac
done

. "$here/scripts/vm-common.sh"
echo "Virtual Macs run with QEMU's $vm_accel_name."

# The rollback test writes about 12 GB. When the disk fills up, QEMU pauses
# the virtual Mac, which looks like a test that hangs forever. -P keeps
# each disk on one line, however long its name.
free_kb="$(df -Pk "${TMPDIR:-/tmp}" | awk 'NR == 2 {print $4}')"
if [ "$free_kb" -lt $((15 * 1024 * 1024)) ]; then
  echo "Only $((free_kb / 1024 / 1024)) GB free in ${TMPDIR:-/tmp}; the tests need about 15 GB." >&2
  exit 1
fi

work="$(mktemp -d "${TMPDIR:-/tmp}/muxtra-all.XXXXXX")"
cleanup() {
  if [ "$keep" = 1 ]; then
    echo "Kept $work"
  else
    rm -rf "$work"
  fi
}
trap cleanup EXIT
say() { printf '\n=== %s\n' "$*"; }
clock() { printf '%d:%02d' $(($1 / 60)) $(($1 % 60)); }

say "Building muxtra"
(cd "$here" && cargo build --release --quiet)
export MUXTRA="$here/target/release/muxtra"

if [ -z "${MUXTRA_TEST_KEY:-}" ] && [ -z "$image" ]; then
  ssh-keygen -q -t ed25519 -N "" -C muxtra-vm-test -f "$work/key"
  export MUXTRA_TEST_KEY="$work/key"
fi

if [ -z "$image" ]; then
  [ -f "$MUXTRA_TEST_KEY.pub" ] || { echo "No public key at $MUXTRA_TEST_KEY.pub" >&2; exit 1; }
  say "Building a test image"
  "$MUXTRA" new "$work/project" --starter base --name muxtra-vm-test --mac iMac14,4 \
    --no-password --no-wifi --yes >/dev/null
  cp "$MUXTRA_TEST_KEY.pub" "$work/project/test.pub"
  # -i.orig works with both macOS's sed and GNU sed.
  sed -i.orig -e 's|^ssh_keys *=.*|ssh_keys = ["test.pub"]|' "$work/project/muxtra.toml"
  rm -f "$work/project/muxtra.toml.orig"
  grep -q '^ssh_keys = \["test.pub"\]' "$work/project/muxtra.toml" \
    || { echo "Could not set the test key in muxtra.toml" >&2; exit 1; }
  started=$SECONDS
  "$MUXTRA" build --manifest "$work/project" --yes
  echo "Built in $(clock $((SECONDS - started)))"
  image="$work/project/build/muxtra-vm-test.img"
fi
[ -f "$image" ] || { echo "No image at $image" >&2; exit 1; }

results=()
failed=0
for t in rollback two-drives unnamed-install startup-disk whole-drive locks; do
  say "test-$t"
  started=$SECONDS
  if "$here/scripts/test-$t.sh" "$image"; then
    results+=("passed  test-$t ($(clock $((SECONDS - started))))")
  else
    results+=("FAILED  test-$t ($(clock $((SECONDS - started))))")
    failed=1
  fi
done

say "test-first-start"
started=$SECONDS
if [ -z "$ready" ]; then
  echo "Building the ready-made image for Macs without a T2 chip"
  "$MUXTRA" image build --family intel --out "$work/ready-made-intel.img" --yes >/dev/null \
    && ready="$work/ready-made-intel.img"
fi
if [ -n "$ready" ] && "$here/scripts/test-first-start.sh" "$ready"; then
  results+=("passed  test-first-start ($(clock $((SECONDS - started))))")
else
  results+=("FAILED  test-first-start ($(clock $((SECONDS - started))))")
  failed=1
fi

say "Summary"
printf '%s\n' "${results[@]}"
if pgrep -f "qemu-system-x86_64.*/muxtra-(rollback|two|startup|unnamed|whole|locks|first)" >/dev/null 2>&1; then
  echo "Warning: a test virtual Mac is still running." >&2
fi
exit "$failed"
