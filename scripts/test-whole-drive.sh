#!/bin/bash
# Proves a whole-drive install (`muxtra poof --host --whole-drive`) in a
# virtual Mac: Muxtra's first start erases what macOS had and home grows
# into that space.
#
#   [MUXTRA_TEST_KEY=~/.ssh/key] scripts/test-whole-drive.sh path/to/build/<name>.img [ssh user]
#
# Makes a disk laid out like a Mac after the install: the Mac's own EFI
# partition, an APFS-typed partition standing in for macOS, then Muxtra's
# four partitions copied from the image. Then:
#   1. a list that misses the "macOS" partition must stop before anything
#      is erased,
#   2. the right list: Muxtra makes itself the startup disk, erases both
#      "macOS" partitions, restarts by itself, and home moves into the
#      front of the drive and grows, keeping its files,
#   3. one more restart changes nothing.
# Takes about 5 minutes on Apple Silicon. Needs QEMU.

set -euo pipefail

image="${1:?Usage: scripts/test-whole-drive.sh path/to/image.img [ssh user]}"
user="${2:-me}"
work="$(mktemp -d "${TMPDIR:-/tmp}/muxtra-whole.XXXXXX")"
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
fail() { printf '\nFAILED: %s\n' "$*" >&2; tail -40 "$work/console.log" >&2 || true; exit 1; }
vm() { ssh "${ssh_opts[@]}" "$user@127.0.0.1" "$@"; }
cleanup() {
  [ -n "${qemu_pid:-}" ] && kill "$qemu_pid" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

say "Making a disk laid out like a Mac after a whole-drive install"
python3 - "$image" "$work/disk.img" <<'EOF'
import struct, sys, uuid, zlib
src, dst = sys.argv[1], sys.argv[2]
S = 512
ESP = uuid.UUID('C12A7328-F81F-11D2-BA4B-00A0C93EC93B')
APFS = uuid.UUID('7C3457EF-0000-11AA-AA11-00306543ECAC')

def read_gpt(f):
    f.seek(S); hdr = f.read(92)
    lba, count, size = struct.unpack_from('<QII', hdr, 72)
    f.seek(lba * S); ents = f.read(count * size)
    parts = {}
    for i in range(count):
        e = ents[i*size:(i+1)*size]
        if e[:16] == b'\0' * 16: continue
        first, last = struct.unpack_from('<QQ', e, 32)
        name = e[56:128].decode('utf-16-le').rstrip('\0')
        parts[name] = (uuid.UUID(bytes_le=e[:16]), uuid.UUID(bytes_le=e[16:32]), first, last)
    return parts

with open(src, 'rb') as f:
    parts = read_gpt(f)
order = ['muxtra-efi', 'muxtra-root-a', 'muxtra-root-b', 'muxtra-home']
total = (24 << 30) // S
mib = (1 << 20) // S
layout = [  # (type, unique, name, sectors, source first sector or None)
    (ESP, uuid.uuid4(), 'EFI System Partition', 300 * mib, None),
    (APFS, uuid.uuid4(), '', 6144 * mib, None),
]
for n in order:
    t, u, first, last = parts[n]
    layout.append((t, u, n, last - first + 1, first))
entries = bytearray(128 * 128)
at = 2048
with open(src, 'rb') as fin, open(dst, 'wb') as out:
    out.truncate(total * S)
    for i, (t, u, name, count, first) in enumerate(layout):
        e = bytearray(128)
        e[:16] = t.bytes_le; e[16:32] = u.bytes_le
        struct.pack_into('<QQQ', e, 32, at, at + count - 1, 0)
        e[56:56 + len(name) * 2] = name.encode('utf-16-le')
        entries[i*128:(i+1)*128] = e
        if first is None:
            # Markers, so the "macOS" partitions are not blank.
            out.seek(at * S); out.write(b'FAKE-MAC-ESP' if t == ESP else b'\0' * 32 + b'NXSB')
        else:
            for off in range(0, count * S, 1 << 20):
                fin.seek(first * S + off); block = fin.read(min(1 << 20, count * S - off))
                if block.strip(b'\0'):
                    out.seek(at * S + off); out.write(block)
        at += count
        at = (at + mib - 1) // mib * mib
    ecrc = zlib.crc32(entries) & 0xffffffff
    def header(this, alt, elba):
        h = bytearray(92)
        h[:8] = b'EFI PART'
        struct.pack_into('<IIIIQQQQ', h, 8, 0x10000, 92, 0, 0, this, alt, 34, total - 34)
        h[56:72] = uuid.uuid4().bytes_le
        struct.pack_into('<QIII', h, 72, elba, 128, 128, ecrc)
        struct.pack_into('<I', h, 16, zlib.crc32(bytes(h)) & 0xffffffff)
        return bytes(h) + b'\0' * (S - 92)
    mbr = bytearray(S)
    mbr[446:462] = bytes([0, 0, 2, 0, 0xEE, 0xFF, 0xFF, 0xFF]) + struct.pack('<II', 1, min(total - 1, 0xffffffff))
    mbr[510:512] = b'\x55\xaa'
    out.seek(0); out.write(mbr)
    out.seek(S); out.write(header(1, total - 1, 2))
    out.seek(2 * S); out.write(entries)
    out.seek((total - 33) * S); out.write(entries)
    out.seek((total - 1) * S); out.write(header(total - 1, 1, total - 33))
EOF
cp "$qemu_share/edk2-i386-vars.fd" "$work/vars.fd"

# Starts the virtual Mac once; it then restarts on its own as told.
qemu-system-x86_64 -machine q35 -accel tcg -cpu max -smp 4 -m 2048 \
  -drive "if=pflash,format=raw,readonly=on,file=$qemu_share/edk2-x86_64-code.fd" \
  -drive "if=pflash,format=raw,file=$work/vars.fd" \
  -drive "if=virtio,file=$work/disk.img,format=raw" \
  -nic "user,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:$port-:22" \
  -display none -monitor none -serial "file:$work/console.log" \
  -smbios "$serial_console" >/dev/null 2>&1 &
qemu_pid=$!
boot_id() { vm cat /proc/sys/kernel/random/boot_id 2>/dev/null || true; }
# wait_up [old boot id]: until the Mac answers (from a start after that one).
wait_up() {
  local until=$((SECONDS + ${2:-600})) id
  while :; do
    id="$(boot_id)"
    [ -n "$id" ] && [ "$id" != "${1:-}" ] && { echo "$id"; return 0; }
    [ $SECONDS -lt $until ] || fail "The virtual Mac did not come back."
    sleep 5
  done
}
restart() { local id; id="$(boot_id)"; vm 'sudo -n systemctl reboot' || true; wait_up "$id" >/dev/null; }

boot="$(wait_up)"
facts="$(vm 'lsblk -rno NAME,PARTUUID,PARTTYPE,PARTLABEL /dev/vda | tail -n +2')"
echo "$facts"
uuid_of() { awk -v n="$1" '$4 == n {print $2}' <<<"$facts"; }
fake_esp="$(awk 'tolower($3) == "c12a7328-f81f-11d2-ba4b-00a0c93ec93b" && $4 != "muxtra-efi" {print $2}' <<<"$facts")"
fake_apfs="$(awk 'tolower($3) == "7c3457ef-0000-11aa-aa11-00306543ecac" {print $2}' <<<"$facts")"
[ -n "$fake_esp" ] && [ -n "$fake_apfs" ] || fail "The disk does not look like a Mac's."
keep=""
for n in muxtra-efi muxtra-root-a muxtra-root-b muxtra-home; do keep+="keep $(uuid_of "$n")"$'\n'; done
vm 'echo still-here > ~/whole-drive-marker'
# What the install leaves on Muxtra's boot partition.
flags() {
  # The boot partition is read-only while anything on it is locked.
  vm "sudo -n muxtra-slot esp-write sh -c 'mkdir -p /boot/efi/muxtra && touch /boot/efi/muxtra/make-startup-disk && cat > /boot/efi/muxtra/take-whole-drive'"
}

say "1. A list that misses part of macOS changes nothing"
printf '%serase %s disk0s1\n' "$keep" "$fake_esp" | flags
restart
sleep 20
log="$(vm 'sudo -n journalctl -b -u muxtra-whole-drive --no-pager -o cat')"
echo "$log"
grep -q "did not know about" <<<"$log" || fail "It should have refused an unknown partition."
left="$(vm 'lsblk -rno PARTUUID /dev/vda')"
grep -q "$fake_esp" <<<"$left" && grep -q "$fake_apfs" <<<"$left" || fail "Something was erased after a refusal."
vm 'sudo -n test -e /boot/efi/muxtra/take-whole-drive' || fail "The list should still be there."
vm 'sudo -n muxtra-slot startup-disk status' | grep -q "starts Muxtra" || fail "Muxtra did not make itself the startup disk."

say "2. The right list: erase, restart, home moves and grows"
printf '%serase %s disk0s1\nerase %s disk0s2\n' "$keep" "$fake_esp" "$fake_apfs" | flags
id="$(boot_id)"
vm 'sudo -n systemctl reboot' || true
until=$((SECONDS + 900))
# /boot/efi is readable by root only.
until vm 'sudo -n test -d /boot/efi/muxtra && ! sudo -n test -e /boot/efi/muxtra/take-whole-drive && ! sudo -n test -e /boot/efi/muxtra/whole-drive-home' 2>/dev/null; do
  [ $SECONDS -lt $until ] || fail "The whole-drive steps did not finish."
  sleep 10
done
report="$(vm 'lsblk -rnbo NAME,PARTTYPE,PARTLABEL,SIZE /dev/vda | tail -n +2; for p in efi home; do echo "$p start $(cat /sys/class/block/$(basename $(readlink -f /dev/muxtra/muxtra-$p))/start)"; done; findmnt -no SOURCE /home; cat ~/whole-drive-marker; sudo -n sh -c "grep -l grow-home /boot/efi/loader/entries/*.conf" || echo no-grow-home; sudo -n ls /boot/efi/muxtra; systemctl is-system-running --wait')"
echo "$report"
# The journal may not survive restarts; the serial console does.
journal="$(tr -d '\r' <"$work/console.log" | grep -a "muxtra: " || true)"
echo "$journal"
grep -qi "7c3457ef" <<<"$report" && fail "The macOS partition is still there."
[ "$(grep -ci "c12a7328" <<<"$report")" = 1 ] || fail "The Mac's own EFI partition is still there."
efi_start="$(awk '$1 == "efi" {print $3}' <<<"$report")"
home_start="$(awk '$1 == "home" {print $3}' <<<"$report")"
[ "$home_start" -lt "$efi_start" ] || fail "Home did not move to the front of the drive."
home_bytes="$(awk '$3 == "muxtra-home" {print $4}' <<<"$report")"
[ "$home_bytes" -gt $((6 << 30)) ] || fail "Home did not grow ($home_bytes bytes)."
grep -q '^still-here$' <<<"$report" || fail "Home lost its files."
grep -q '^no-grow-home$' <<<"$report" || fail "The boot entry still asks to move home."
grep -q 'startup-before' <<<"$report" && fail "There is no other system to go back to, but the old startup disk was kept."
grep -qE '^(running|degraded)$' <<<"$report" || fail "The system did not finish starting."
grep -q "macOS is erased" <<<"$journal" || fail "The first start did not say it erased macOS."
grep -q "Home now fills" <<<"$journal" || fail "The start after did not say it moved home."
vm 'sudo -n muxtra-slot startup-disk status' | grep -q "starts Muxtra" || fail "Muxtra is not the startup disk."

say "3. Another restart changes nothing"
before="$(vm 'lsblk -rnbo PARTUUID,SIZE /dev/vda')"
restart
after="$(vm 'lsblk -rnbo PARTUUID,SIZE /dev/vda')"
[ "$before" = "$after" ] || fail "The drive changed on a normal restart."
vm 'cat ~/whole-drive-marker' | grep -q still-here || fail "Home lost its files after a restart."

kill "$qemu_pid" 2>/dev/null || true
wait "$qemu_pid" 2>/dev/null || true
qemu_pid=""
say "Whole-drive install works"
