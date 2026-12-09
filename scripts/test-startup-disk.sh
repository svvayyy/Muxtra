#!/bin/bash
# Proves `muxtra-slot startup-disk` in a virtual Mac: Muxtra makes itself
# the startup disk, the firmware then starts it with no key pressed, and
# `startup-disk before` puts the old setting back exactly.
#
#   [MUXTRA_TEST_KEY=~/.ssh/key] scripts/test-startup-disk.sh path/to/build/<name>.img [ssh user]
#
# The virtual Mac has a second, empty disk that its firmware tries first,
# like a Mac whose startup disk is macOS. Takes about 3 minutes.

set -euo pipefail

image="${1:?Usage: scripts/test-startup-disk.sh path/to/image.img [ssh user]}"
user="${2:-me}"
work="$(mktemp -d "${TMPDIR:-/tmp}/muxtra-startup.XXXXXX")"
qemu_share="$(dirname "$(command -v qemu-system-x86_64)")/../share/qemu"
# Images have no serial console (on a real Mac that UART belongs to
# Bluetooth). systemd-boot adds this one from SMBIOS, in virtual Macs only.
serial_console="type=11,value=io.systemd.boot.kernel-cmdline-extra=console=ttyS0,,115200"
port=$((20000 + RANDOM % 20000))
ssh_opts=(-p "$port" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null
  -o LogLevel=ERROR -o BatchMode=yes -o ConnectTimeout=5)
[ -n "${MUXTRA_TEST_KEY:-}" ] && ssh_opts+=(-i "$MUXTRA_TEST_KEY" -o IdentitiesOnly=yes)

say() { printf '\n== %s\n' "$*"; }
fail() { printf '\nFAILED: %s\n' "$*" >&2; tail -20 "$work/console.log" >&2 || true; exit 1; }
vm() { ssh "${ssh_opts[@]}" "$user@127.0.0.1" "$@"; }
cleanup() {
  [ -n "${qemu_pid:-}" ] && kill "$qemu_pid" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

cp -c "$image" "$work/disk.img" 2>/dev/null || cp "$image" "$work/disk.img"
cp "$qemu_share/edk2-i386-vars.fd" "$work/vars.fd"
# The "other system": an empty disk the firmware tries first.
python3 -c "open('$work/other.img','wb').truncate(64 << 20)"

# start [--bootindex]: boots with the other disk first in firmware order
# unless the firmware's own variables say otherwise.
start() {
  : >"$work/console.log"
  qemu-system-x86_64 -machine q35 -accel tcg -cpu max -smp 4 -m 2048 \
    -drive "if=pflash,format=raw,readonly=on,file=$qemu_share/edk2-x86_64-code.fd" \
    -drive "if=pflash,format=raw,file=$work/vars.fd" \
    -drive "if=none,id=other,file=$work/other.img,format=raw" \
    -device virtio-blk-pci,drive=other \
    -drive "if=none,id=mux,file=$work/disk.img,format=raw" \
    -device virtio-blk-pci,drive=mux \
    -nic "user,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:$port-:22" \
    -display none -monitor none -serial "file:$work/console.log" \
    -smbios "$serial_console" >/dev/null 2>&1 &
  qemu_pid=$!
}
wait_ssh() {
  local until=$((SECONDS + ${1:-300}))
  until vm true 2>/dev/null; do
    [ $SECONDS -lt $until ] || return 1
    sleep 5
  done
}
stop() { kill "$qemu_pid" 2>/dev/null || true; wait "$qemu_pid" 2>/dev/null || true; qemu_pid=""; }

say "First start (the firmware finds Muxtra on its own, like holding Option)"
start
wait_ssh || fail "The virtual Mac did not start."
grep -m1 "BdsDxe: loading" "$work/console.log" || true
vm 'sudo -n muxtra-slot startup-disk status'
before="$(vm 'sudo -n sh -c "cat /sys/firmware/efi/efivars/BootOrder-8be4df61-93ca-11d2-aa0d-00e098032b8c | od -An -tx1"' | tr -d ' \n')"
echo "BootOrder before: $before"

say "The note for agents comes back when it is missing (as after an update)"
vm 'test -f ~/AGENTS.md' || fail "No note for agents in the home folder."
vm 'rm -f ~/AGENTS.md && sudo -n systemctl start muxtra-agents-note.service && grep -q "This Mac runs Muxtra" ~/AGENTS.md' \
  || fail "The note for agents did not come back."
vm 'echo mine > ~/AGENTS.md && sudo -n systemctl start muxtra-agents-note.service && grep -qx mine ~/AGENTS.md' \
  || fail "The note for agents replaced the user's own file."

say "Making Muxtra the startup disk"
vm 'sudo -n muxtra-slot startup-disk muxtra'
vm 'sudo -n muxtra-slot startup-disk status' | grep -q "starts Muxtra" || fail "status does not say Muxtra."
after="$(vm 'sudo -n sh -c "cat /sys/firmware/efi/efivars/BootOrder-8be4df61-93ca-11d2-aa0d-00e098032b8c | od -An -tx1"' | tr -d ' \n')"
echo "BootOrder after: $after"
[ "$after" != "$before" ] || fail "BootOrder did not change."
vm 'sudo -n muxtra-slot startup-disk muxtra' >/dev/null
again="$(vm 'sudo -n sh -c "cat /sys/firmware/efi/efivars/BootOrder-8be4df61-93ca-11d2-aa0d-00e098032b8c | od -An -tx1"' | tr -d ' \n')"
[ "$again" = "$after" ] || fail "Running it twice changed BootOrder again: $again"
vm 'sudo -n systemctl reboot' || true
stop

say "Restarting with no key pressed"
start
wait_ssh || fail "The firmware did not start Muxtra by itself."
first="$(grep -m1 "BdsDxe: loading" "$work/console.log" || true)"
echo "$first"
grep -q '"Muxtra"' <<<"$first" || fail "The firmware tried something else first: $first"

say "Putting the old setting back"
vm 'sudo -n muxtra-slot startup-disk before'
restored="$(vm 'sudo -n sh -c "cat /sys/firmware/efi/efivars/BootOrder-8be4df61-93ca-11d2-aa0d-00e098032b8c | od -An -tx1"' | tr -d ' \n')"
echo "BootOrder restored: $restored"
[ "$restored" = "$before" ] || fail "The old BootOrder was not put back."
again="$(vm 'sudo -n muxtra-slot startup-disk before' 2>&1 || true)"
grep -q "never changed" <<<"$again" || fail "A second 'before' should say nothing to undo: $again"
stop

say "startup-disk works"
