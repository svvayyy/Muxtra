#!/bin/bash
# Proves the locked kernel, bootloader and SSH settings (boot.locked) in a
# virtual Mac:
#
#   1. after the first start, all three are locked: the boot partition is
#      read-only, the kernel packages are held, the SSH settings are
#      immutable, the boot files are recorded,
#   2. root (as an agent with sudo would) cannot change them with the usual
#      tools: writing the boot partition, bootctl, apt, update-initramfs,
#      or unlocking without an approval or with the wrong key,
#   3. a change that gets around the lock (remounting the boot partition)
#      is seen,
#   4. an approved unlock lets the kernel change (and only the kernel),
#      and `muxtra-slot lock` locks it again,
#   5. an unlock locks again on its own when its time runs out,
#   6. a restart locks again,
#   7. SSH: root cannot change the locked SSH settings, the keys from
#      muxtra.toml still let you in after an agent breaks the usual SSH
#      setup, a restart turns a disabled SSH server back on, getting around
#      the lock is seen, and an approved unlock lets them change,
#   8. updates still work while locked, with an approval, and not without,
#   9. when the screen turns off is not locked: it is what the image asks
#      for (10 minutes with no typing, unless its muxtra.toml says
#      otherwise) from the first start and after an update, and root can
#      change it (to never, here) while everything else stays locked,
#  10. what closing the lid does is what the image asks for (nothing,
#      unless its muxtra.toml asks for sleep), in logind's live settings,
#      from the first start and after an update; and with "nothing", a lid
#      that closes (a switch made through /dev/uinput, as a MacBook's lid
#      looks to Linux) leaves the Mac running.
#  11. a cable comes before Wi-Fi: the network cable's default routes
#      (IPv4 and IPv6) have metric 100, from the first start.
#
#   [MUXTRA_TEST_KEY=~/.ssh/key] scripts/test-locks.sh path/to/build/<name>.img [ssh user]
#
# The image must also do nothing when the lid closes (the starters'
# default); MUXTRA_TEST_LID=suspend,suspend,ignore tests an image built with
# hardware.sleep_on_lid_close = true instead.
#
# The image must lock all three (the starters do). Approvals are signed with
# MUXTRA_TEST_KEY (or your default key), which the image must accept.
# Works on a copy of the image. Needs QEMU. About 15 minutes on Apple
# Silicon. The virtual Mac is stopped when the test ends.

set -euo pipefail

image="${1:?Usage: scripts/test-locks.sh path/to/image.img [ssh user]}"
user="${2:-me}"
. "$(dirname "$0")/vm-common.sh"
work="$(mktemp -d "${TMPDIR:-/tmp}/muxtra-locks.XXXXXX")"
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
cp "$vm_vars" "$work/vars.fd"
qemu-system-x86_64 -machine q35 "${vm_accel[@]}" -smp 4 -m 2048 \
  -drive "if=pflash,format=raw,readonly=on,file=$vm_code" \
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
  expect lock-list bootloader,kernel,ssh
  expect lock-unlocked ""
  expect lock-esp ro
  expect lock-record yes
  expect lock-changed ""
  expect lock-ssh held
}
initrd_sha() { vm 'sudo -n sha256sum /boot/efi/muxtra-a/initrd' | cut -c1-64; }
# Whether slot A's boot entry has the test word added to /etc/kernel/cmdline.
# (Output is read whole before grep -q, which would cut ssh off early and
# fail the pipe under pipefail.)
entry_has_test_word() { grep -q 'muxtra\.locktest' <<<"$(vm 'sudo -n cat /boot/efi/loader/entries/muxtra-a.conf')"; }
held_kernels() { vm 'apt-mark showhold' | grep -c '^linux-image-' || true; }

# Seconds with no typing before the screen turns off (0: never), as the
# running Linux has it.
screen_off() { vm 'cat /sys/module/kernel/parameters/consoleblank'; }
# The same, as the image asks for it: its minutes, or the usual 10.
screen_asked() {
  local minutes
  minutes="$(vm 'cat /etc/muxtra/screen-off-minutes 2>/dev/null || echo 10')"
  [[ "$minutes" =~ ^([0-9]|[1-5][0-9]|60)$ ]] || fail "The image's screen-off time is \"$minutes\", not 0 to 60 minutes."
  echo $((minutes * 60))
}

# What logind does right now when the lid closes: on battery, plugged in,
# and with another screen plugged in.
lid() {
  vm 'for p in HandleLidSwitch HandleLidSwitchExternalPower HandleLidSwitchDocked; do
        busctl get-property org.freedesktop.login1 /org/freedesktop/login1 org.freedesktop.login1.Manager "$p"
      done' | sed 's/^s "\(.*\)"$/\1/' | paste -sd, -
}
# The same, as the image asks for it (its logind drop-in).
lid_asked() {
  vm 'test -s /etc/systemd/logind.conf.d/muxtra-lid.conf' || fail "The image has no logind setting for the lid."
  if vm 'grep -qx HandleLidSwitch=suspend /etc/systemd/logind.conf.d/muxtra-lid.conf'; then
    echo suspend,suspend,ignore
  else
    echo ignore,ignore,ignore
  fi
}
lid_closed() {
  vm 'busctl get-property org.freedesktop.login1 /org/freedesktop/login1 org.freedesktop.login1.Manager LidClosed'
}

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
vm_expect_wired_first
asked="$(screen_asked)"
echo "The screen turns off after $asked s with no typing (0: never)."
[ "$(screen_off)" = "$asked" ] || fail "The screen should turn off after $asked s with no typing, but Linux says $(screen_off) s."
# What the image was built to do, from outside it: not read from the image,
# so a build that writes the wrong thing fails here.
lid_want="${MUXTRA_TEST_LID:-ignore,ignore,ignore}"
echo "Closing the lid: $lid_want (on battery, plugged in, with another screen)."
[ "$(lid_asked)" = "$lid_want" ] || fail "The image's logind setting does $(lid_asked) when the lid closes, not $lid_want."
[ "$(lid)" = "$lid_want" ] || fail "logind should do $lid_want when the lid closes, but does $(lid)."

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
grep -q '^Locked: bootloader kernel ssh\.$' <<<"$(vm 'sudo -n muxtra-slot lock')" || fail "lock did not say what it locked."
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

say "7. SSH settings"
vm 'systemctl show -p ExecStart ssh.service' | grep -q -- '-f /etc/muxtra/ssh/sshd_config' \
  || fail "The SSH server does not start with Muxtra's locked settings."
for f in /etc/muxtra/ssh/sshd_config "/etc/muxtra/ssh/authorized_keys/$user" /etc/muxtra/ssh/authorized_keys \
         /etc/systemd/system/ssh.service.d /etc/muxtra/locked /etc/muxtra/approvers; do
  flags="$(vm "lsattr -d $f")"
  [[ "${flags%% *}" == *i* ]] || fail "$f is not immutable."
done
# Root, as an agent with sudo would, with the usual tools.
vm 'sudo -n sh -c "echo PasswordAuthentication yes >> /etc/muxtra/ssh/sshd_config" 2>&1' && fail "Root changed the locked SSH settings."
vm "sudo -n rm -f /etc/muxtra/ssh/authorized_keys/$user 2>&1" && fail "Root removed the keys from muxtra.toml."
vm 'sudo -n sh -c "printf \"[Service]\\nExecStart=\\n\" > /etc/systemd/system/ssh.service.d/zz.conf" 2>&1' \
  && fail "Root added a drop-in for the SSH server."
vm 'sudo -n sh -c ": > /etc/muxtra/locked" 2>&1' && fail "Root emptied the lock list."
vm 'sudo -n sh -c "echo ssh-ed25519 AAAA agent >> /etc/muxtra/approvers" 2>&1' && fail "Root added an approver."
out="$(vm 'sudo -n DEBIAN_FRONTEND=noninteractive apt-get -y -q remove openssh-server 2>&1')" && fail "apt removed the SSH server."
grep -q "SSH settings are locked" <<<"$out" || fail "apt did not say the SSH settings are locked: $out"
# What agents do to the usual SSH setup by accident: the person's own key
# file, Debian's SSH settings and options, and the "do not run" file.
vm 'mv ~/.ssh ~/.ssh.gone'
vm 'sudo -n sh -c "echo DenyUsers '"$user"' >> /etc/ssh/sshd_config; echo PubkeyAuthentication no > /etc/ssh/sshd_config.d/00-agent.conf; echo SSHD_OPTS=\"-o PubkeyAuthentication=no\" >> /etc/default/ssh; touch /etc/ssh/sshd_not_to_be_run"'
vm 'sudo -n systemctl restart ssh.service' || fail "The SSH server did not restart."
sleep 2
[ "$(vm 'echo in')" = in ] || fail "The keys from muxtra.toml did not let you in after the usual SSH setup broke."
vm 'mv ~/.ssh.gone ~/.ssh'
vm 'sudo -n sh -c "sed -i \"/^DenyUsers /d\" /etc/ssh/sshd_config; rm -f /etc/ssh/sshd_config.d/00-agent.conf /etc/ssh/sshd_not_to_be_run; sed -i \"/^SSHD_OPTS=.*PubkeyAuthentication=no/d\" /etc/default/ssh"'
# A disabled and masked SSH server comes back with a restart.
vm 'sudo -n systemctl disable ssh.service >/dev/null 2>&1; sudo -n systemctl mask ssh.service >/dev/null 2>&1'
[ "$(vm 'systemctl is-enabled ssh.service' || true)" = masked ] || fail "Could not mask the SSH server for the test."
restart
[ "$(vm 'systemctl is-enabled ssh.service')" = enabled ] || fail "The restart did not turn the SSH server back on."
expect_held
# Getting around the lock is seen.
vm 'sudo -n sh -c "chattr -i /etc/muxtra/ssh/sshd_config && echo \"# changed by hand\" >> /etc/muxtra/ssh/sshd_config && chattr +i /etc/muxtra/ssh/sshd_config"'
expect lock-changed ssh
grep -q '/etc/muxtra/ssh/sshd_config' <<<"$(fact lock-changed-detail)" || fail "The detail does not name the SSH settings file."
# (Written in place: the folder stays immutable, so sed -i could not
# make its temporary file there.)
vm 'sudo -n sh -c "chattr -i /etc/muxtra/ssh/sshd_config && grep -v \"changed by hand\" /etc/muxtra/ssh/sshd_config > /tmp/sshd_config.muxtra && cat /tmp/sshd_config.muxtra > /etc/muxtra/ssh/sshd_config && rm /tmp/sshd_config.muxtra && chattr +i /etc/muxtra/ssh/sshd_config"'
expect_held
# An approved unlock lets them change; the boot partition stays read-only.
vm 'sudo -n muxtra-slot unlock ssh 2>&1' && fail "Unlocked SSH without an approval."
a="$(approval "unlock ssh")"
vm "sudo -n muxtra-slot unlock ssh --approval $a"
grep -q '^ssh' <<<"$(fact lock-unlocked)" || fail "The SSH settings are not unlocked."
expect lock-ssh open
expect lock-esp ro
vm 'sudo -n sh -c "echo ClientAliveInterval 60 >> /etc/muxtra/ssh/sshd_config"' || fail "The unlocked SSH settings could not be changed."
vm 'sudo -n systemctl reload ssh.service' || fail "The SSH server did not take the changed settings."
grep -q '^Locked: bootloader kernel ssh\.$' <<<"$(vm 'sudo -n muxtra-slot lock ssh')" || fail "lock ssh did not say what it locked."
expect_held
vm 'sudo -n sh -c "echo ClientAliveInterval 30 >> /etc/muxtra/ssh/sshd_config" 2>&1' && fail "The SSH settings stayed changeable after lock."
[ "$(vm 'echo in')" = in ] || fail "Signing in failed after the SSH settings changed."
# Each unlock runs out on its own time: a longer unlock of the kernel
# afterwards does not keep the SSH settings open.
a="$(approval "unlock ssh")"
vm "sudo -n muxtra-slot unlock ssh --minutes 1 --approval $a"
a="$(approval "unlock kernel")"
vm "sudo -n muxtra-slot unlock kernel --minutes 30 --approval $a"
echo "Waiting for the SSH unlock to run out..."
sleep 80
expect lock-ssh held
grep -q '^kernel' <<<"$(fact lock-unlocked)" || fail "The kernel should still be unlocked."
vm 'sudo -n muxtra-slot lock kernel' >/dev/null
expect_held

say "8. Updates still work while locked, with an approval"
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

say "9. When the screen turns off is not locked"
# Slot B is the update: it brings its own time with it.
[ "$(screen_asked)" = "$asked" ] || fail "The update asks for another screen-off time than the image it was made from."
[ "$(screen_off)" = "$asked" ] || fail "After the update the screen should turn off after $asked s, but Linux says $(screen_off) s."
# It is set by the running system, never on the kernel command line.
case " $(vm 'cat /proc/cmdline') " in
  *" consoleblank="*|*" video="*) fail "The kernel command line sets the screen: $(vm 'cat /proc/cmdline')" ;;
esac
vm 'echo 0 | sudo -n tee /etc/muxtra/screen-off-minutes >/dev/null && sudo -n systemctl restart muxtra-screen-off.service' \
  || fail "Root could not change when the screen turns off."
[ "$(screen_off)" = 0 ] || fail "With 0 minutes the screen should stay on, but Linux says $(screen_off) s."
expect_held
restart
[ "$(screen_off)" = 0 ] || fail "After a restart with 0 minutes the screen should stay on, but Linux says $(screen_off) s."
vm 'echo 61 | sudo -n tee /etc/muxtra/screen-off-minutes >/dev/null && sudo -n systemctl restart muxtra-screen-off.service' \
  || fail "A screen-off time that cannot be made the service fail."
[ "$(screen_off)" = 600 ] || fail "A screen-off time that cannot be should mean the usual 600 s, but Linux says $(screen_off) s."
vm 'sudo -n rm /etc/muxtra/screen-off-minutes && sudo -n systemctl restart muxtra-screen-off.service'
[ "$(screen_off)" = 600 ] || fail "Without the file the screen should turn off after 600 s, but Linux says $(screen_off) s."
expect_held

say "10. Closing the lid"
# Slot B is the update: it brings its own lid setting with it.
[ "$(lid_asked)" = "$lid_want" ] || fail "The update asks for another lid setting than the image it was made from."
[ "$(lid)" = "$lid_want" ] || fail "After the update logind should do $lid_want when the lid closes, but does $(lid)."
case " $(vm 'cat /proc/cmdline') " in
  *" mem_sleep_default="*|*" nohibernate"*|*" acpi_sleep="*) fail "The kernel command line changes sleep: $(vm 'cat /proc/cmdline')" ;;
esac
if [ "$lid_want" = ignore,ignore,ignore ]; then
  # A lid switch, made the way the kernel makes a MacBook's (an input
  # device with the SW_LID switch). It stays closed until the test is done
  # looking (/tmp/muxtra-lid.open), or two minutes at most.
  # Perl is in every Debian system; nothing is added to the image for it.
  vm 'cat >/tmp/muxtra-lid.pl' <<'PERL'
use strict;
open(my $fh, "+<", "/dev/uinput") or die "Cannot open /dev/uinput: $!\n";
sub io { ioctl($fh, $_[0], $_[1]) or die sprintf("ioctl 0x%x: %s\n", $_[0], $!); }
io(0x40045564, 5);                      # UI_SET_EVBIT EV_SW
io(0x4004556d, 0);                      # UI_SET_SWBIT SW_LID
io(0x405c5503, pack("S4 a80 L", 6, 0x1d6b, 0x4c1d, 1, "Muxtra test lid", 0));  # UI_DEV_SETUP
io(0x5501, 0);                          # UI_DEV_CREATE
sub lid { syswrite($fh, pack("q q S S l", 0, 0, 5, 0, $_[0]) . pack("q q S S l", 0, 0, 0, 0, 0)) == 48 or die "write: $!\n"; }
sleep 5;
lid(1);
for (1 .. 120) { last if -e "/tmp/muxtra-lid.open"; sleep 1; }
lid(0);
sleep 2;
io(0x5502, 0);                          # UI_DEV_DESTROY
PERL
  vm 'rm -f /tmp/muxtra-lid.open; sudo -n modprobe uinput' || fail "The uinput module is missing."
  id="$(boot_id)"
  since="$(vm 'date +%s')"
  vm 'sudo -n systemd-run --quiet --collect --unit muxtra-test-lid perl /tmp/muxtra-lid.pl' \
    || fail "Could not start the test lid."
  until=$((SECONDS + 20))
  until [ "$(lid_closed)" = "b true" ]; do
    [ $SECONDS -lt $until ] || { vm 'sudo -n journalctl -u muxtra-test-lid -u systemd-logind --no-pager -n 20' || true; fail "logind never saw the test lid close."; }
    sleep 1
  done
  echo "The lid is closed."
  sleep 8
  # Still here, the same start, and nothing went to sleep.
  [ "$(boot_id)" = "$id" ] || fail "The Mac restarted when the lid closed."
  [ "$(lid_closed)" = "b true" ] || fail "The lid should still be closed."
  [ "$(vm 'systemctl is-system-running')" = running ] || fail "Something stopped when the lid closed."
  vm 'touch /tmp/muxtra-lid.open'
  until=$((SECONDS + 30))
  until [ "$(lid_closed)" = "b false" ]; do
    [ $SECONDS -lt $until ] || fail "logind never saw the test lid open."
    sleep 1
  done
  log="$(vm "sudo -n journalctl -b --since @$since --no-pager -o cat")"
  grep -qx 'Lid closed.' <<<"$log" || fail "logind did not log the lid closing."
  grep -qx 'Lid opened.' <<<"$log" || fail "logind did not log the lid opening."
  if grep -E 'Suspending|Hibernating|suspend entry|Powering off|Rebooting' <<<"$log"; then
    fail "Closing the lid tried to put the Mac to sleep or turn it off."
  fi
  vm 'rm -f /tmp/muxtra-lid.pl /tmp/muxtra-lid.open'
  echo "Closing the lid did nothing, and the Mac kept running."
else
  echo "This image asks for sleep when the lid closes; a virtual Mac cannot wake from it, so no lid is closed here."
fi
expect_held

say "Locks hold, unlock and come back as they should"
