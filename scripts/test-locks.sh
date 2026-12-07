#!/bin/bash
# Proves the locked kernel and bootloader (boot.locked) in a virtual Mac:
#
#   1. after the first start, both are locked: the boot partition is
#      read-only, the kernel packages are held, the boot files are recorded,
#   2. root (as an agent with sudo would) cannot change them with the usual
#      tools: writing the boot partition, bootctl, apt, update-initramfs,
#      or unlocking without an approval or with the wrong key,
#   3. a change that gets around the lock (remounting the boot partition)
#      is seen,
#   4. an approved unlock lets the kernel change (and only the kernel),
#      and `muxtra-slot lock` locks it again,
#   5. an unlock locks again on its own when its time runs out,
#   6. a restart locks again,
#   7. updates still work while locked, with an approval, and not without.
#
#   [MUXTRA_TEST_KEY=~/.ssh/key] scripts/test-locks.sh path/to/build/<name>.img [ssh user]
#
# The image must lock both (the starters do). Approvals are signed with
# MUXTRA_TEST_KEY (or your default key), which the image must accept.
# Works on a copy of the image. Needs QEMU. About 15 minutes on Apple
# Silicon. The virtual Mac is stopped when the test ends.

set -euo pipefail

image="${1:?Usage: scripts/test-locks.sh path/to/image.img [ssh user]}"
user="${2:-me}"
work="$(mktemp -d "${TMPDIR:-/tmp}/muxtra-locks.XXXXXX")"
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

# The update for step 7 is the image's own slot A, as in test-rollback.sh.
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
qemu-system-x86_64 -machine q35 -accel tcg -cpu max -smp 4 -m 2048 \
  -drive "if=pflash,format=raw,readonly=on,file=$qemu_share/edk2-x86_64-code.fd" \
  -drive "if=pflash,format=raw,file=$work/vars.fd" \
  -drive "if=virtio,file=$work/disk.img,format=raw" \
  -nic "user,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:$port-:22" \
  -display none -monitor none -serial "file:$work/console.log" \
  -smbios "$serial_console" >/dev/null 2>&1 &
qemu_pid=$!

boot_id() { vm cat /proc/sys/kernel/random/boot_id 2>/dev/null || true; }
# wait_up [old boot id]: until the Mac answers (from a start after that
# one) and has finished starting.
wait_up() {
  local until=$((SECONDS + 600)) id
  while [ $SECONDS -lt $until ]; do
    id="$(boot_id)"
    if [ -n "$id" ] && [ "$id" != "${1:-}" ]; then
      vm 'systemctl is-system-running --wait >/dev/null 2>&1; true'
      return 0
    fi
    sleep 5
  done
  fail "The virtual Mac did not come up."
}
restart() { local id; id="$(boot_id)"; vm 'sudo -n systemctl reboot' || true; sleep 10; wait_up "$id"; }

# fact KEY: one line of `muxtra-slot locks --facts`.
facts() { vm 'sudo -n muxtra-slot locks --facts'; }
fact() { facts | awk -F '\t' -v k="$1" '$1 == k {print $2}'; }
expect() { [ "$(fact "$1")" = "$2" ] || { facts; fail "$1 should be \"$2\"."; }; }
expect_held() {
  expect lock-list bootloader,kernel
  expect lock-unlocked ""
  expect lock-esp ro
  expect lock-record yes
  expect lock-changed ""
}
initrd_sha() { vm 'sudo -n sha256sum /boot/efi/muxtra-a/initrd' | cut -c1-64; }
# Whether slot A's boot entry has the test word added to /etc/kernel/cmdline.
# (Output is read whole before grep -q, which would cut ssh off early and
# fail the pipe under pipefail.)
entry_has_test_word() { grep -q 'muxtra\.locktest' <<<"$(vm 'sudo -n cat /boot/efi/loader/entries/muxtra-a.conf')"; }
held_kernels() { vm 'apt-mark showhold' | grep -c '^linux-image-' || true; }

# approval ACTION [KEY]: a one-time approval for the virtual Mac, signed the
# way `muxtra update` and `muxtra unlock` sign one.
approval() {
  local key="${2:-${MUXTRA_TEST_KEY:-}}" k nonce
  if [ -z "$key" ]; then
    for k in ~/.ssh/id_ed25519 ~/.ssh/id_ecdsa ~/.ssh/id_rsa; do
      [ -f "$k" ] && { key="$k"; break; }
    done
  fi
  nonce="$(vm 'sudo -n muxtra-slot approve-start')"
  printf 'muxtra %s %s\n' "$1" "$nonce" | ssh-keygen -Y sign -q -n muxtra -f "$key" | base64 | tr -d '\n'
}

say "Starting the virtual Mac"
wait_up

say "1. Locked after the first start"
facts
expect_held
grep -qx ro <<<"$(vm 'findmnt -no OPTIONS /boot/efi' | tr ',' '\n')" || fail "/boot/efi is not mounted read-only."
[ "$(held_kernels)" -ge 1 ] || fail "The kernel packages are not held."
[ "$(vm 'systemctl is-system-running')" = running ] || { vm 'systemctl --failed --no-legend'; fail "Something failed to start."; }

say "2. Root cannot change them with the usual tools"
before="$(initrd_sha)"
vm 'sudo -n touch /boot/efi/EFI/muxtra-test 2>&1' && fail "Root could write to the boot partition."
out="$(vm 'sudo -n bootctl install 2>&1')" && fail "bootctl install ran."
grep -q "bootloader is locked" <<<"$out" || fail "bootctl install did not say why: $out"
out="$(vm 'sudo -n bootctl update 2>&1')" || fail "bootctl update should end quietly (apt runs it)."
grep -q "bootloader is locked" <<<"$out" || fail "bootctl update did not say why: $out"
out="$(vm 'sudo -n DEBIAN_FRONTEND=noninteractive apt-get -y -q --allow-change-held-packages remove linux-image-amd64 2>&1')" \
  && fail "apt removed the kernel."
grep -q "kernel is locked" <<<"$out" || fail "apt did not say the kernel is locked: $out"
grep -q " ok installed$" <<<"$(vm 'dpkg-query -W -f "\${Status}" linux-image-amd64')" || fail "The kernel package is gone."
out="$(vm 'sudo -n DEBIAN_FRONTEND=noninteractive apt-get -y -q remove systemd-boot 2>&1')" && fail "apt removed the bootloader."
grep -q "bootloader is locked" <<<"$out" || fail "apt did not say the bootloader is locked: $out"
# A harmless extra word for the kernel, which kernel-install would carry to
# the boot entry with the new initrd.
vm 'sudo -n sh -c "echo \"\$(cat /etc/kernel/cmdline) muxtra.locktest=1\" > /etc/kernel/cmdline"'
out="$(vm 'sudo -n update-initramfs -u 2>&1')" || fail "update-initramfs failed: $out"
grep -q "kernel is locked" <<<"$out" || fail "update-initramfs did not say the kernel is locked: $out"
[ "$(initrd_sha)" = "$before" ] || fail "The initrd on the boot partition changed while locked."
entry_has_test_word && fail "The boot entry changed while locked."
out="$(vm 'sudo -n muxtra-slot refresh 2>&1')" || fail "refresh failed: $out"
entry_has_test_word && fail "muxtra-slot refresh changed the boot entry while locked."
vm 'sudo -n muxtra-slot unlock kernel 2>&1' && fail "Unlocked without an approval."
ssh-keygen -q -t ed25519 -N "" -C muxtra-wrong-key -f "$work/wrong"
a="$(approval "unlock kernel" "$work/wrong")"
vm "sudo -n muxtra-slot unlock kernel --approval $a 2>&1" && fail "Unlocked with a key that is not in muxtra.toml."
a="$(approval "unlock bootloader")"
vm "sudo -n muxtra-slot unlock kernel --approval $a 2>&1" && fail "An approval for the bootloader unlocked the kernel."
expect_held
[ "$(vm 'systemctl is-system-running')" = running ] || fail "Something failed after the refused changes."

say "3. A change that gets around the lock is seen"
vm 'sudo -n sh -c "mount -o remount,rw /boot/efi && echo \"# changed by hand\" >> /boot/efi/loader/loader.conf"'
facts
expect lock-esp rw
expect lock-changed bootloader
grep -q 'loader/loader.conf' <<<"$(fact lock-changed-detail)" || fail "The detail does not name the file."
vm 'sudo -n sh -c "sed -i \"/changed by hand/d\" /boot/efi/loader/loader.conf && mount -o remount,ro /boot/efi"'
expect_held

say "4. An approved unlock lets the kernel change, and lock locks it again"
a="$(approval "unlock kernel")"
vm "sudo -n muxtra-slot unlock kernel --approval $a"
facts
grep -q '^kernel' <<<"$(fact lock-unlocked)" || fail "The kernel is not unlocked."
expect lock-esp rw
[ "$(held_kernels)" = 0 ] || fail "The kernel packages are still held."
out="$(vm 'sudo -n bootctl install 2>&1')" && fail "bootctl install ran while only the kernel was unlocked."
vm 'sudo -n update-initramfs -u >/dev/null 2>&1' || fail "update-initramfs failed while unlocked."
entry_has_test_word || fail "The kernel settings did not reach the boot entry while unlocked."
grep -q '^Locked: bootloader kernel\.$' <<<"$(vm 'sudo -n muxtra-slot lock')" || fail "lock did not say what it locked."
facts
# The new entry is now the one Muxtra expects.
expect_held
[ "$(held_kernels)" -ge 1 ] || fail "The kernel packages were not held again."

say "5. An unlock locks again on its own when its time runs out"
a="$(approval "unlock kernel,bootloader")"
vm "sudo -n muxtra-slot unlock kernel bootloader --minutes 1 --approval $a"
expect lock-esp rw
echo "Waiting for the unlock to run out..."
sleep 80
facts
expect_held
[ "$(held_kernels)" -ge 1 ] || fail "The kernel packages were not held again."

say "6. A restart locks again"
a="$(approval "unlock kernel")"
vm "sudo -n muxtra-slot unlock kernel --approval $a"
vm 'sudo -n update-initramfs -u >/dev/null 2>&1' || fail "update-initramfs failed while unlocked."
restart
facts
expect_held
[ "$(held_kernels)" -ge 1 ] || fail "The kernel packages were not held after the restart."

say "7. Updates still work while locked, with an approval"
out="$(gzip -1 -c "$work/root.img" | vm "gzip -dc | sudo -n muxtra-slot install --size $root_bytes --sha256 $root_sha 2>&1")" \
  && fail "An update without an approval was installed."
grep -q "needs an approval" <<<"$out" || fail "The refused update did not say why: $out"
grep -q '^Slot B: empty$' <<<"$(vm 'sudo -n muxtra-slot status')" || fail "The refused update touched slot B."
a="$(approval "install $root_sha")"
gzip -1 -c "$work/root.img" \
  | vm "gzip -dc | sudo -n muxtra-slot install --size $root_bytes --sha256 $root_sha --approval $a"
expect_held
restart
until=$((SECONDS + 180))
until grep -q '^Slot B: .*, works$' <<<"$(vm 'sudo -n muxtra-slot status')"; do
  [ $SECONDS -lt $until ] || { vm 'sudo -n muxtra-slot status'; fail "Slot B was not confirmed as working."; }
  sleep 5
done
status="$(vm 'sudo -n muxtra-slot status')"
echo "$status"
grep -q '^Running slot B\.$' <<<"$status" || fail "The update did not start."
facts
expect_held

say "Locks hold, unlock and come back as they should"
