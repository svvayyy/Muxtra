#!/bin/bash
# Proves that Muxtra uses only the drive it started from when a second
# Muxtra drive (same partition names) is plugged in.
#
#   [MUXTRA_TEST_KEY=~/.ssh/key] scripts/test-two-drives.sh path/to/build/<name>.img [ssh user]
#
# Makes a second drive from the image with `muxtra poof-write` (new
# partition IDs, like a real second stick), then starts a virtual Mac with
# both drives twice: once from each. Each time, root, /boot/efi, /home and
# /dev/muxtra must all be on the drive it started from.
# Takes about 3 minutes on Apple Silicon. Needs QEMU and a built `muxtra`.

set -euo pipefail

image="${1:?Usage: scripts/test-two-drives.sh path/to/image.img [ssh user]}"
user="${2:-me}"
here="$(cd "$(dirname "$0")/.." && pwd)"
muxtra="${MUXTRA:-$here/target/release/muxtra}"
work="$(mktemp -d "${TMPDIR:-/tmp}/muxtra-two.XXXXXX")"
qemu_share="$(dirname "$(command -v qemu-system-x86_64)")/../share/qemu"
# Images have no serial console (on a real Mac that UART belongs to
# Bluetooth). systemd-boot adds this one from SMBIOS, in virtual Macs only.
serial_console="type=11,value=io.systemd.boot.kernel-cmdline-extra=console=ttyS0,,115200"
port=$((20000 + RANDOM % 20000))
ssh_opts=(-p "$port" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null
  -o LogLevel=ERROR -o BatchMode=yes -o ConnectTimeout=5)
# MUXTRA_TEST_KEY: the private key to sign in with, if not a default one.
[ -n "${MUXTRA_TEST_KEY:-}" ] && ssh_opts+=(-i "$MUXTRA_TEST_KEY" -o IdentitiesOnly=yes)

say() { printf '\n== %s\n' "$*"; }
fail() { printf '\nFAILED: %s\n' "$*" >&2; tail -30 "$work/console.log" >&2 || true; exit 1; }
vm() { ssh "${ssh_opts[@]}" "$user@127.0.0.1" "$@"; }
cleanup() {
  [ -n "${qemu_pid:-}" ] && kill "$qemu_pid" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

say "Making two drives"
cp -c "$image" "$work/one.img" 2>/dev/null || cp "$image" "$work/one.img"
: >"$work/two.img"
# 16 GB, so it has room for both system slots.
"$muxtra" poof-write --image "$image" --device "$work/two.img" --size $((16 << 30)) >/dev/null 2>&1 \
  || fail "Could not make the second drive."

# boot_from FIRST: starts the virtual Mac from one.img (vda) or two.img (vdb).
boot_from() {
  local a=1 b=2
  [ "$1" = two ] && { a=2; b=1; }
  cp "$qemu_share/edk2-i386-vars.fd" "$work/vars.fd"
  : >"$work/console.log"
  qemu-system-x86_64 -machine q35 -accel tcg -cpu max -smp 4 -m 2048 \
    -drive "if=pflash,format=raw,readonly=on,file=$qemu_share/edk2-x86_64-code.fd" \
    -drive "if=pflash,format=raw,file=$work/vars.fd" \
    -drive "if=none,id=one,file=$work/one.img,format=raw" \
    -device "virtio-blk-pci,drive=one,bootindex=$a" \
    -drive "if=none,id=two,file=$work/two.img,format=raw" \
    -device "virtio-blk-pci,drive=two,bootindex=$b" \
    -nic "user,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:$port-:22" \
    -display none -monitor none -serial "file:$work/console.log" \
    -smbios "$serial_console" >/dev/null 2>&1 &
  qemu_pid=$!
  local until=$((SECONDS + 300))
  until vm true 2>/dev/null; do
    [ $SECONDS -lt $until ] || fail "The virtual Mac did not start."
    sleep 5
  done
}

stop() { kill "$qemu_pid" 2>/dev/null || true; wait "$qemu_pid" 2>/dev/null || true; qemu_pid=""; }

# expect_disk DISK: everything Muxtra uses is on DISK.
expect_disk() {
  local report
  report="$(vm 'for m in / /boot/efi /home; do printf "%s %s\n" "$m" "$(lsblk -no PKNAME "$(findmnt -no SOURCE "$m")")"; done
    for l in /dev/muxtra/*; do printf "%s %s\n" "$l" "$(lsblk -no PKNAME "$(readlink -f "$l")")"; done
    sudo -n muxtra-slot status')"
  echo "$report"
  local wrong
  wrong="$(awk -v d="$1" 'NF == 2 && $1 ~ /^\// && $2 != d' <<<"$report")"
  [ -z "$wrong" ] || fail "Not everything is on $1:
$wrong"
  grep -q '^/dev/muxtra/muxtra-root-b ' <<<"$report" || fail "/dev/muxtra is incomplete."
  grep -q '^Slot A: .*, works$' <<<"$report" || fail "muxtra-slot did not read this drive's boot entries."
}

say "1. Started from the first drive, with the second plugged in"
boot_from one
expect_disk vda
stop

say "2. Started from the second drive, with the first plugged in"
boot_from two
expect_disk vdb
stop

say "Both drives passed"
