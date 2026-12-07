#!/bin/bash
# Proves that Muxtra names its own partitions on first boot when an
# installer could not (macOS has no way to set GPT partition names).
#
#   [MUXTRA_TEST_KEY=~/.ssh/key] scripts/test-unnamed-install.sh path/to/build/<name>.img [ssh user]
#
# Boots the image once to copy out its kernel and initrd, blanks every
# partition name in a copy, then starts that copy with muxtra.name=... the
# way an install from macOS does. The system must come up with all four
# partitions named and mounted. Takes about 3 minutes on Apple Silicon.

set -euo pipefail

image="${1:?Usage: scripts/test-unnamed-install.sh path/to/image.img [ssh user]}"
user="${2:-me}"
work="$(mktemp -d "${TMPDIR:-/tmp}/muxtra-unnamed.XXXXXX")"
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

start() {
  cp "$qemu_share/edk2-i386-vars.fd" "$work/vars.fd"
  : >"$work/console.log"
  qemu-system-x86_64 -machine q35 -accel tcg -cpu max -smp 4 -m 2048 \
    -drive "if=pflash,format=raw,readonly=on,file=$qemu_share/edk2-x86_64-code.fd" \
    -drive "if=pflash,format=raw,file=$work/vars.fd" \
    -drive "if=virtio,file=$work/disk.img,format=raw" \
    -nic "user,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:$port-:22" \
    -display none -monitor none -serial "file:$work/console.log" \
    -smbios "$serial_console" "$@" >/dev/null 2>&1 &
  qemu_pid=$!
  local until=$((SECONDS + 300))
  until vm true 2>/dev/null; do
    [ $SECONDS -lt $until ] || fail "The virtual Mac did not start."
    sleep 5
  done
}
stop() { kill "$qemu_pid" 2>/dev/null || true; wait "$qemu_pid" 2>/dev/null || true; qemu_pid=""; }

say "Copying out the kernel and initrd"
cp -c "$image" "$work/disk.img" 2>/dev/null || cp "$image" "$work/disk.img"
start
vm 'sudo -n cat /boot/efi/muxtra-a/linux' >"$work/linux"
vm 'sudo -n cat /boot/efi/muxtra-a/initrd' >"$work/initrd"
cmdline="$(vm 'cat /etc/kernel/cmdline')"
stop

say "Blanking every partition name"
names="$(python3 - "$work/disk.img" <<'EOF'
import struct, sys, uuid, zlib
p = sys.argv[1]
with open(p, 'r+b') as f:
    def fix(hlba):
        f.seek(hlba * 512); hdr = bytearray(f.read(512))
        hsize = struct.unpack_from('<I', hdr, 12)[0]
        alt = struct.unpack_from('<Q', hdr, 32)[0]
        lba, count, size = struct.unpack_from('<QII', hdr, 72)
        f.seek(lba * 512); ents = bytearray(f.read(count * size))
        out = []
        for i in range(count):
            e = ents[i*size:(i+1)*size]
            if e[:16] == b'\0' * 16: continue
            name = e[56:128].decode('utf-16-le').rstrip('\0')
            out.append(f"{uuid.UUID(bytes_le=bytes(e[16:32]))}:{name}:{uuid.UUID(bytes_le=bytes(e[:16]))}")
            ents[i*size+56:i*size+128] = b'\0' * 72
        f.seek(lba * 512); f.write(ents)
        struct.pack_into('<I', hdr, 88, zlib.crc32(ents) & 0xffffffff)
        struct.pack_into('<I', hdr, 16, 0)
        struct.pack_into('<I', hdr, 16, zlib.crc32(bytes(hdr[:hsize])) & 0xffffffff)
        f.seek(hlba * 512); f.write(hdr)
        return alt, out
    alt, out = fix(1)
    fix(alt)
print(','.join(out))
EOF
)"
echo "muxtra.name=$names"

say "Starting the unnamed copy, as an install from macOS does"
# Started without systemd-boot, so the serial console goes on the command line.
start -kernel "$work/linux" -initrd "$work/initrd" -append "$cmdline muxtra.name=$names console=ttyS0,115200"
report="$(vm 'lsblk -no PARTLABEL | grep . | paste -sd, -; for m in / /boot/efi /home; do findmnt -no SOURCE "$m"; done | paste -sd, -; ls /dev/muxtra | paste -sd, -; systemctl is-system-running --wait')"
echo "$report"
grep -q '^muxtra-efi,muxtra-root-a,muxtra-root-b,muxtra-home$' <<<"$report" || fail "The partitions were not named."
grep -q '^muxtra-efi,muxtra-home,muxtra-root-a,muxtra-root-b$' <<<"$report" || fail "/dev/muxtra is incomplete."
grep -qE '^(running|degraded)$' <<<"$report" || fail "The system did not finish starting."
stop

say "Partitions were named on first boot"
