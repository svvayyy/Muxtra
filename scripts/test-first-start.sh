#!/bin/bash
# Proves the first start of a ready-made image in a virtual Mac: a fresh
# image plus the settings an install writes on its boot partition comes up
# with the right name, user, keys, password, Wi-Fi, locks and screen-off
# time; the settings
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

say "Settings like an install writes them"
"$muxtra" new "$work/project" --starter agent --name "$name" --mac MacBookPro13,3 \
  --no-password --no-wifi --yes >/dev/null
cp "$key.pub" "$work/project/test.pub"
# muxtra check signs in with the private key next to it.
install -m 0600 "$key" "$work/project/test"
sed -i.bak -e 's|^ssh_keys *=.*|ssh_keys = ["test.pub"]|' "$work/project/muxtra.toml"
grep -q '^ssh_keys = \["test.pub"\]' "$work/project/muxtra.toml" || fail "Could not set the test key."
# A screen-off time that is neither Muxtra's usual 10 minutes nor Linux's
# own "never", so only the settings can explain it.
printf '\n[hardware]\nscreen_off_minutes = 7\n' >>"$work/project/muxtra.toml"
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
"$muxtra" image settings --manifest "$work/project" --image "$image" --out "$work/disk.img" >/dev/null

start() {
  : >"$work/console.log"
  qemu-system-x86_64 -machine q35 "${accel[@]}" -smp 4 -m 2048 \
    -drive "if=pflash,format=raw,readonly=on,file=$code" \
    -drive "if=pflash,format=raw,file=$work/vars.fd" \
    -drive "if=virtio,file=$work/disk.img,format=raw" \
    -nic "user,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:$port-:22" \
    -display none -monitor none -serial "file:$work/console.log" \
    -smbios "$serial_console" >/dev/null 2>&1 &
  qemu_pid=$!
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
stop

say "muxtra check"
"$muxtra" check --manifest "$work/project" --image "$work/disk.img" --json >"$work/check.json" || true
cat "$work/check.json"
grep -q '"ok": true' "$work/check.json" || fail "muxtra check did not pass."
grep -q '"name": "First start"' "$work/check.json" || fail "muxtra check has no First start row."
grep -q '"detail": "turns off after 7 min without typing"' "$work/check.json" || fail "muxtra check does not say when the screen turns off."

say "The first start works"
