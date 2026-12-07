#!/bin/bash
# Proves A/B updates and automatic rollback in a virtual Intel Mac.
#
#   [MUXTRA_TEST_KEY=~/.ssh/key] scripts/test-rollback.sh path/to/build/<name>.img [ssh user]
#
# Boots a copy of a built image (the image itself is not changed), then:
#   1. installs a good update into slot B and checks the Mac stays on it,
#   2. installs an update whose kernel panics (broken initrd) and checks
#      the Mac goes back to slot B after three tries,
#   2b. same for an update without /sbin/init (would otherwise hang),
#   3. installs an update where SSH does not start and checks the same,
#   4. installs a good update into slot A again.
# Takes 15 to 30 minutes on Apple Silicon, where Intel is emulated.
# Needs QEMU (brew install qemu) and an SSH key the image accepts.

set -euo pipefail

image="${1:?Usage: scripts/test-rollback.sh path/to/image.img [ssh user]}"
user="${2:-me}"
work="$(mktemp -d "${TMPDIR:-/tmp}/muxtra-rollback.XXXXXX")"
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

# The update is the image's own slot A, read straight out of the image.
read -r root_offset root_bytes < <(python3 - "$image" <<'EOF'
import struct, sys
with open(sys.argv[1], 'rb') as f:
    f.seek(512); hdr = f.read(92)
    assert hdr[:8] == b'EFI PART'
    lba, count, size = struct.unpack_from('<QII', hdr, 72)
    f.seek(lba * 512)
    for _ in range(count):
        e = f.read(size)
        name = e[56:128].decode('utf-16-le').rstrip('\0')
        if name == 'muxtra-root-a':
            first, last = struct.unpack_from('<QQ', e, 32)
            print(first * 512, (last - first + 1) * 512)
            break
EOF
)
[ -n "$root_offset" ] || fail "The image has no muxtra-root-a partition."
say "Reading the update out of the image ($((root_bytes / 1048576)) MB)"
python3 - "$image" "$root_offset" "$root_bytes" "$work/root.img" <<'EOF'
import sys
src, off, n, dst = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4]
with open(src, 'rb') as f, open(dst, 'wb') as o:
    f.seek(off)
    while n:
        b = f.read(min(n, 8 << 20)); n -= len(b)
        if b.count(0) == len(b): o.seek(len(b), 1)
        else: o.write(b)
    o.truncate()
EOF
root_sha="$(shasum -a 256 "$work/root.img" | cut -d' ' -f1)"

cp -c "$image" "$work/disk.img" 2>/dev/null || cp "$image" "$work/disk.img"
cp "$qemu_share/edk2-i386-vars.fd" "$work/vars.fd"

boot() {
  qemu-system-x86_64 -machine q35 -accel tcg -cpu max -smp 4 -m 2048 \
    -drive "if=pflash,format=raw,readonly=on,file=$qemu_share/edk2-x86_64-code.fd" \
    -drive "if=pflash,format=raw,file=$work/vars.fd" \
    -drive "if=virtio,file=$work/disk.img,format=raw" \
    -nic "user,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:$port-:22" \
    -display none -monitor none -serial "file:$work/console.log" \
    -smbios "$serial_console" \
    -no-shutdown >/dev/null 2>&1 &
  qemu_pid=$!
}

# Waits until SSH answers, for up to $1 seconds.
wait_ssh() {
  local until=$((SECONDS + $1))
  while [ $SECONDS -lt $until ]; do
    vm true 2>/dev/null && return 0
    sleep 5
  done
  return 1
}

# Waits until the Mac has confirmed (or given up on) its start: no trial.
wait_settled() {
  local until=$((SECONDS + 120))
  while [ $SECONDS -lt $until ]; do
    vm 'sudo -n /usr/lib/systemd/systemd-bless-boot status 2>/dev/null || echo clean' \
      | grep -qv indeterminate && return 0
    sleep 3
  done
  return 1
}

status() { vm 'sudo -n muxtra-slot status'; }

# approval ACTION: a one-time approval for the virtual Mac, signed with the
# test key the way `muxtra update` and `muxtra unlock` sign one.
approval() {
  local key="${MUXTRA_TEST_KEY:-}" k nonce
  if [ -z "$key" ]; then
    for k in ~/.ssh/id_ed25519 ~/.ssh/id_ecdsa ~/.ssh/id_rsa; do
      [ -f "$k" ] && { key="$k"; break; }
    done
  fi
  nonce="$(vm 'sudo -n muxtra-slot approve-start')"
  printf 'muxtra %s %s\n' "$1" "$nonce" | ssh-keygen -Y sign -q -n muxtra -f "$key" | base64 | tr -d '\n'
}

# The image locks its kernel, so each update needs an approval.
install_update() {
  local a
  a="$(approval "install $root_sha")"
  gzip -1 -c "$work/root.img" \
    | vm "gzip -dc | sudo -n muxtra-slot install --size $root_bytes --sha256 $root_sha --approval $a"
}

restart() { vm 'sudo -n systemctl reboot' || true; sleep 10; }

expect_slot() {
  local want="$1" s
  s="$(status)"
  echo "$s"
  grep -q "^Running slot $want\.$" <<<"$s" || fail "Expected to be running slot $want."
}

say "Starting the virtual Mac"
boot
wait_ssh 300 || fail "The virtual Mac did not start."
expect_slot A
vm 'test -f /boot/efi/loader/entries/muxtra-a.conf || sudo -n test -f /boot/efi/loader/entries/muxtra-a.conf' \
  || fail "Slot A has no boot entry."

say "1. A good update into slot B"
install_update
status
restart
wait_ssh 300 || fail "Slot B did not start."
wait_settled || fail "Slot B never confirmed its start."
expect_slot B
status | grep -q '^Slot B: .*, works$' || fail "Slot B was not confirmed as working."

say "2. An update whose kernel panics (broken initrd) goes back to B"
install_update
# The boot partition is read-only while the kernel is locked.
vm 'sudo -n muxtra-slot esp-write sh -c "head -c 1048576 /dev/urandom > /boot/efi/muxtra-a/initrd && sync"'
restart
wait_ssh 900 || fail "The Mac did not come back after the broken update."
wait_settled || true
expect_slot B
status | grep -q 'did not start after its update' || fail "Slot A was not marked as failed."
echo "Kernel panics seen: $(grep -c 'Rebooting in 10 seconds' "$work/console.log" || true)"

say "2b. An update without /sbin/init goes back to B"
install_update
vm 'sudo -n sh -c "mount /dev/disk/by-partlabel/muxtra-root-a /mnt && rm -f /mnt/sbin/init && umount /mnt"'
restart
wait_ssh 900 || fail "The Mac did not come back after the update without init."
wait_settled || true
expect_slot B
status | grep -q 'did not start after its update' || fail "Slot A was not marked as failed."
grep -q 'has no /sbin/init' "$work/console.log" || fail "The missing init was not reported."

say "3. An update where SSH does not start goes back to B"
install_update
vm 'sudo -n sh -c "mount /dev/disk/by-partlabel/muxtra-root-a /mnt && ln -sf /dev/null /mnt/etc/systemd/system/ssh.service && umount /mnt"'
restart
wait_ssh 1200 || fail "The Mac did not come back after the update without SSH."
wait_settled || true
expect_slot B
status | grep -q 'did not start after its update' || fail "Slot A was not marked as failed."

say "4. A good update into slot A again"
install_update
restart
wait_ssh 300 || fail "Slot A did not start."
wait_settled || fail "Slot A never confirmed its start."
expect_slot A
status | grep -q '^Slot A: .*, works$' || fail "Slot A was not confirmed as working."

say "All rollback tests passed"
