#!/bin/bash
# Proves the first start of a ready-made image in a virtual Mac: a fresh
# image plus the settings an install writes on its boot partition comes up
# with the right name, user, keys, password, Wi-Fi, locks, screen-off
# time and lid setting (sleep, which the image itself does not do: logind
# takes it at once, and a lid switch closed through /dev/uinput puts the
# virtual Mac to sleep, and it wakes again); the settings
# and their secrets are gone from the boot partition and from the system;
# the coding agents get set up in the background; and `muxtra check`
# passes. A second start leaves everything as it is.
#
#   [MUXTRA_TEST_KEY=~/.ssh/key] [MUXTRA=path/to/muxtra] \
#     scripts/test-first-start.sh path/to/ready-made.img
#
# Make the image with `muxtra image build --family intel --out <path>`.
# Without MUXTRA_TEST_KEY a throwaway key is made. Needs QEMU, and the
# internet (Claude Code is downloaded at the first start). Uses KVM when
# /dev/kvm is there (Linux), else emulation (about 10 minutes on Apple
# Silicon).

set -euo pipefail

image="${1:?Usage: scripts/test-first-start.sh path/to/ready-made.img}"
here="$(cd "$(dirname "$0")/.." && pwd)"
muxtra="${MUXTRA:-$here/target/release/muxtra}"
work="$(mktemp -d "${TMPDIR:-/tmp}/muxtra-first.XXXXXX")"
serial_console="type=11,value=io.systemd.boot.kernel-cmdline-extra=console=ttyS0,,115200"
port=$((20000 + RANDOM % 20000))
user=me
name=first-start-test

say() { printf '\n== %s\n' "$*"; }
fail() { printf '\nFAILED: %s\n' "$*" >&2; tail -30 "$work/console.log" >&2 || true; exit 1; }
cleanup() {
  [ -n "${qemu_pid:-}" ] && kill "$qemu_pid" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

[ -x "$muxtra" ] || { echo "No muxtra at $muxtra. Run cargo build --release, or set MUXTRA." >&2; exit 1; }

# UEFI firmware: Homebrew's QEMU, or Debian/Ubuntu's ovmf package.
qemu_share="$(dirname "$(command -v qemu-system-x86_64)")/../share/qemu"
if [ -f "$qemu_share/edk2-x86_64-code.fd" ]; then
  code="$qemu_share/edk2-x86_64-code.fd" vars="$qemu_share/edk2-i386-vars.fd"
elif [ -f /usr/share/OVMF/OVMF_CODE_4M.fd ]; then
  code=/usr/share/OVMF/OVMF_CODE_4M.fd vars=/usr/share/OVMF/OVMF_VARS_4M.fd
else
  echo "No UEFI firmware for QEMU found (install QEMU, or the ovmf package)." >&2
  exit 1
fi
if [ -w /dev/kvm ]; then accel=(-accel kvm -cpu host); wait_s=300; else accel=(-accel tcg -cpu max); wait_s=900; fi

key="${MUXTRA_TEST_KEY:-}"
if [ -z "$key" ]; then
  ssh-keygen -q -t ed25519 -N "" -C muxtra-first-start-test -f "$work/key"
  key="$work/key"
fi
ssh_opts=(-p "$port" -i "$key" -o IdentitiesOnly=yes -o StrictHostKeyChecking=no
  -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o BatchMode=yes -o ConnectTimeout=5)
vm() { ssh "${ssh_opts[@]}" "$user@127.0.0.1" "$@"; }
# What logind does right now when the lid closes: on battery, plugged in,
# and with another screen plugged in.
lid() {
  vm 'for p in HandleLidSwitch HandleLidSwitchExternalPower HandleLidSwitchDocked; do
        busctl get-property org.freedesktop.login1 /org/freedesktop/login1 org.freedesktop.login1.Manager "$p"
      done' | sed 's/^s "\(.*\)"$/\1/' | paste -sd, -
}

say "Settings like an install writes them"
"$muxtra" new "$work/project" --starter agent --name "$name" --mac MacBookPro13,3 \
  --no-password --no-wifi --yes >/dev/null
cp "$key.pub" "$work/project/test.pub"
# muxtra check signs in with the private key next to it.
install -m 0600 "$key" "$work/project/test"
sed -i.bak -e 's|^ssh_keys *=.*|ssh_keys = ["test.pub"]|' "$work/project/muxtra.toml"
grep -q '^ssh_keys = \["test.pub"\]' "$work/project/muxtra.toml" || fail "Could not set the test key."
# A screen-off time that is neither Muxtra's usual 10 minutes nor Linux's
# own "never", and sleep when the lid closes (the image itself does
# nothing), so only the settings can explain them.
printf '\n[hardware]\nscreen_off_minutes = 7\nsleep_on_lid_close = true\n' >>"$work/project/muxtra.toml"
# A throwaway password and Wi-Fi network: only their hash and derived key
# go into the settings, and both must be gone after the first start.
password="$(od -An -N12 -tx1 /dev/urandom | tr -d ' \n')"
printf '%s\n' "$password" | "$muxtra" passwd --manifest "$work/project" --password-stdin >/dev/null
printf '%s\n' "$(od -An -N12 -tx1 /dev/urandom | tr -d ' \n')" \
  | "$muxtra" wifi add "Test Network" --password-stdin --manifest "$work/project" >/dev/null
"$muxtra" image show-settings --manifest "$work/project" --family intel --out "$work/settings" >/dev/null
hash="$(sed -n 's/^password //p' "$work/settings")"
psk="$(base64 -d <<<"$(sed -n 's/^wifi [^ ]* //p' "$work/settings")" 2>/dev/null | sed -n 's/^PreSharedKey=//p')"
[ -n "$hash" ] && [ -n "$psk" ] || fail "The settings have no password hash or Wi-Fi key."
grep -qx 'screen-off-minutes 7' "$work/settings" || fail "The settings do not say when the screen turns off."
grep -qx 'sleep-on-lid-close yes' "$work/settings" || fail "The settings do not ask for sleep when the lid closes."
"$muxtra" image settings --manifest "$work/project" --image "$image" --out "$work/disk.img" >/dev/null

start() {
  : >"$work/console.log"
  qemu-system-x86_64 -machine q35 "${accel[@]}" -smp 4 -m 2048 \
    -drive "if=pflash,format=raw,readonly=on,file=$code" \
    -drive "if=pflash,format=raw,file=$work/vars.fd" \
    -drive "if=virtio,file=$work/disk.img,format=raw" \
    -nic "user,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:$port-:22" \
    -display none -monitor "unix:$work/monitor,server,nowait" -serial "file:$work/console.log" \
    -smbios "$serial_console" >/dev/null 2>&1 &
  qemu_pid=$!
}
# monitor COMMAND: runs a QEMU monitor command and prints its answer.
monitor() {
  python3 - "$work/monitor" "$1" <<'PY'
import socket, sys, time
s = socket.socket(socket.AF_UNIX)
s.settimeout(5)
s.connect(sys.argv[1])
s.sendall(sys.argv[2].encode() + b"\n")
out, end = b"", time.time() + 3
while time.time() < end:
    try:
        b = s.recv(4096)
    except socket.timeout:
        break
    if not b:
        break
    out += b
    if sys.argv[2].encode() in out and out.rstrip().endswith(b"(qemu)"):
        break
s.close()
print(out.decode(errors="replace"))
PY
}
# vm_status: "running", "suspended" (asleep), or what else QEMU says.
vm_status() {
  monitor 'info status' | tr -d '\r' | sed -n 's/^VM status: //p' | sed 's/^paused (suspended)$/suspended/' | tail -1
}
wait_ssh() {
  local until=$((SECONDS + $1))
  until vm true 2>/dev/null; do
    [ $SECONDS -lt $until ] || return 1
    kill -0 "$qemu_pid" 2>/dev/null || return 1
    sleep 5
  done
}
stop() {
  vm 'sudo -n systemctl poweroff' >/dev/null 2>&1 || true
  for _ in $(seq 60); do kill -0 "$qemu_pid" 2>/dev/null || break; sleep 1; done
  kill "$qemu_pid" 2>/dev/null || true
  wait "$qemu_pid" 2>/dev/null || true
  qemu_pid=""
}
cp "$vars" "$work/vars.fd"

say "First start"
started=$SECONDS
start
wait_ssh "$wait_s" || fail "Could not sign in as $user with the key from the settings."
echo "Signed in after $((SECONDS - started)) s."
# Let the start finish: Muxtra's own writes open the boot partition for a
# moment (the first start takes the locked files' fingerprint).
vm 'systemctl is-system-running --wait >/dev/null 2>&1 || true'

say "Name, user, keys, password"
[ "$(vm hostname)" = "$name" ] || fail "The machine name is $(vm hostname), not $name."
vm "grep -qx '127.0.1.1 $name' /etc/hosts" || fail "/etc/hosts does not name $name."
vm "id -nG | grep -qw sudo" || fail "$user is not in the sudo group."
vm "grep -qF '$(cut -d' ' -f2 "$key.pub")' ~/.ssh/authorized_keys" || fail "The key is not in ~/.ssh/authorized_keys."
vm "sudo -n grep -qF '$(cut -d' ' -f2 "$key.pub")' /etc/muxtra/ssh/authorized_keys/$user" || fail "The key is not in Muxtra's locked SSH keys."
vm "sudo -n grep -qF '$(cut -d' ' -f2 "$key.pub")' /etc/muxtra/approvers" || fail "The key cannot approve unlocks."
vm "sudo -n getent shadow $user | cut -d: -f2" | grep -qxF "$hash" || fail "The password hash is not $user's."
vm "test ! -e /etc/systemd/system/getty@tty1.service.d/muxtra-autologin.conf" || fail "A password is set, but the screen signs in by itself."
vm "test -f ~/AGENTS.md && grep -q 'Edits to /etc/ssh/sshd_config' ~/AGENTS.md" || fail "No note for agents in the home folder."

say "Wi-Fi, kernel options, locks"
vm "sudo -n test -f '/var/lib/iwd/Test Network.psk'" || fail "The Wi-Fi network was not saved."
[ "$(vm "sudo -n stat -c %a '/var/lib/iwd/Test Network.psk'")" = 600 ] || fail "The Wi-Fi file is readable by others."
vm "sudo -n grep -qx 'PreSharedKey=$psk' '/var/lib/iwd/Test Network.psk'" || fail "The Wi-Fi key is not the one from the settings."
want_args="$(sed -n 's/^kernel-args //p' "$work/settings")"
for a in $want_args; do
  vm "grep -qw -- '$a' /etc/kernel/cmdline" || fail "/etc/kernel/cmdline lacks $a."
done
[ "$(vm 'cat /etc/muxtra/locked | paste -sd, -')" = "bootloader,kernel,ssh" ] || fail "The locks are not the ones in the settings."
vm 'sudo -n muxtra-slot locks' | tee "$work/locks.txt"
grep -q "Boot partition: read-only" "$work/locks.txt" || fail "The boot partition is not read-only."
grep -q "SSH settings: unchangeable" "$work/locks.txt" || fail "The SSH settings are not locked."
vm 'sudo -n lsattr -d /etc/muxtra/locked' | grep -q '^[^ ]*i' || fail "The lock list can be changed."

say "The screen turns off when the settings say"
[ "$(vm 'cat /etc/muxtra/screen-off-minutes')" = 7 ] || fail "The screen-off time is not the one from the settings."
[ "$(vm 'cat /sys/module/kernel/parameters/consoleblank')" = 420 ] \
  || fail "The screen should turn off after 7 minutes (420 s) with no typing, but Linux says $(vm 'cat /sys/module/kernel/parameters/consoleblank') s."

say "Closing the lid puts it to sleep, as the settings say"
# The image comes with "nothing"; the first start changed it and had logind
# take it at once, without a restart.
vm 'grep -qx HandleLidSwitch=suspend /etc/systemd/logind.conf.d/muxtra-lid.conf' \
  || fail "The logind setting for the lid is not the one from the settings."
[ "$(lid)" = suspend,suspend,ignore ] || fail "logind should put the Mac to sleep when the lid closes, but does $(lid)."

say "The settings are wiped"
vm "sudo -n test ! -e /boot/efi/muxtra/setup/settings" || fail "The settings file is still on the boot partition."
vm "sudo -n test ! -e /etc/muxtra/setup/settings" || fail "A settings file is still in /etc/muxtra/setup."
esp="$(vm 'readlink -f /dev/muxtra/muxtra-efi')"
for secret in "$hash" "$psk"; do
  if vm "sudo -n grep -c -F -a -- '$secret' $esp" >/dev/null 2>&1; then
    fail "A secret from the settings is still on the boot partition's disk blocks."
  fi
  if vm "sudo -n grep -r -F -q -- '$secret' /var/lib/muxtra" 2>/dev/null; then
    fail "A secret from the settings is still in /var/lib/muxtra."
  fi
done
[ "$(vm 'sudo -n stat -c %a /var/lib/muxtra/setup')" = 700 ] || fail "/var/lib/muxtra/setup is readable by others."

say "Drivers and coding agents (in the background)"
until=$((SECONDS + 900))
while :; do
  state="$(vm 'sudo -n /usr/lib/muxtra/setup status --facts' | sed -n 's/^setup-state\t//p')"
  [ "$state" = done ] && break
  if [ $SECONDS -ge $until ]; then
    vm 'sudo -n /usr/lib/muxtra/setup status; sudo -n cat /var/lib/muxtra/setup/steps' || true
    fail "The first start did not finish within 15 minutes (state: $state)."
  fi
  sleep 15
done
vm 'sudo -n /usr/lib/muxtra/setup status'
vm 'PATH=$HOME/.local/bin:$PATH; codex --version && claude --version' || fail "The coding agents do not run."
vm 'test -L /usr/local/bin/claude && test -L /usr/local/bin/codex' || fail "The agents are not on the PATH for SSH commands."
vm "sudo -n test ! -e /var/lib/muxtra/setup/settings" || fail "The settings copy was not tidied up."

say "Closing the lid puts it to sleep, and it wakes again"
# A lid switch made the way the kernel makes a MacBook's (an input device
# with the SW_LID switch), through /dev/uinput. Perl is in every Debian
# system; nothing is added to the image for it.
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
[ "$(vm_status)" = running ] || fail "QEMU's monitor does not answer (VM status: $(vm_status))."
id="$(vm 'cat /proc/sys/kernel/random/boot_id')"
since="$(vm 'date +%s')"
vm 'rm -f /tmp/muxtra-lid.open; sudo -n modprobe uinput && sudo -n systemd-run --quiet --collect --unit muxtra-test-lid perl /tmp/muxtra-lid.pl' \
  || fail "Could not start the test lid."
# Asleep, QEMU says the virtual Mac is suspended. No SSH meanwhile: a
# connection the sleep cuts off could hang.
until=$((SECONDS + 120))
until [ "$(vm_status)" = suspended ]; do
  [ $SECONDS -lt $until ] || fail "Closing the lid did not put the Mac to sleep (VM status: $(vm_status))."
  sleep 2
done
echo "Asleep. Waking it."
monitor system_wakeup >/dev/null
until=$((SECONDS + 60))
until [ "$(vm_status)" = running ]; do
  [ $SECONDS -lt $until ] || fail "The Mac did not wake after sleeping (VM status: $(vm_status))."
  monitor system_wakeup >/dev/null
  sleep 2
done
wait_ssh 180 || fail "The Mac did not answer after waking."
# Open the lid at once: a lid still closed after the wake would put it to
# sleep again.
vm 'touch /tmp/muxtra-lid.open'
[ "$(vm 'cat /proc/sys/kernel/random/boot_id')" = "$id" ] || fail "The Mac restarted instead of sleeping."
log="$(vm "sudo -n journalctl -b --since @$since --no-pager -o cat")"
grep -qx 'Lid closed.' <<<"$log" || fail "logind did not log the lid closing."
grep -q 'PM: suspend entry' <<<"$log" || fail "The Mac did not go to sleep when the lid closed."
grep -q 'PM: suspend exit' <<<"$log" || fail "The Mac did not come back from sleep."
sleep 5
vm 'rm -f /tmp/muxtra-lid.pl /tmp/muxtra-lid.open'
echo "Closing the lid put it to sleep, as the settings ask, and it woke again."
stop

say "A second start leaves it as it is"
start
wait_ssh "$wait_s" || fail "The second start did not come up."
[ "$(vm hostname)" = "$name" ] || fail "The name changed on the second start."
vm 'systemctl show -p ActiveState --value muxtra-setup.service' | grep -qx inactive \
  || fail "The first-start setup ran again."
vm 'systemctl is-system-running --wait >/dev/null 2>&1 || true'
[ "$(vm 'cat /sys/module/kernel/parameters/consoleblank')" = 420 ] \
  || fail "The screen-off time did not last to the second start."
[ "$(lid)" = suspend,suspend,ignore ] || fail "The lid setting did not last to the second start (logind does $(lid))."
stop

say "muxtra check"
"$muxtra" check --manifest "$work/project" --image "$work/disk.img" --json >"$work/check.json" || true
cat "$work/check.json"
grep -q '"ok": true' "$work/check.json" || fail "muxtra check did not pass."
grep -q '"name": "First start"' "$work/check.json" || fail "muxtra check has no First start row."
grep -q '"detail": "turns off after 7 min without typing"' "$work/check.json" || fail "muxtra check does not say when the screen turns off."
grep -q '"detail": "closing the lid puts the Mac to sleep, as muxtra.toml asks (hardware.sleep_on_lid_close)"' "$work/check.json" \
  || fail "muxtra check does not say what closing the lid does."

say "The first start works"
