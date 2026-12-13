# Shared by the virtual-Mac test scripts. Sourced, not run:
#
#   . "$(dirname "$0")/vm-common.sh"
#
# Finds QEMU and its UEFI firmware, and picks the fastest way to run an
# Intel (x86-64) virtual Mac on this computer. Sets:
#
#   vm_accel        QEMU options, as an array: "${vm_accel[@]}"
#   vm_accel_name   hvf, kvm or tcg
#   vm_code         the firmware itself (read-only)
#   vm_vars         a blank copy of the firmware's settings; copy it first
#
# hvf on an Intel Mac, kvm on Intel or AMD Linux when /dev/kvm can be
# opened, and tcg everywhere else. tcg emulates the Intel processor in
# software (as on Apple silicon), several times slower. Every timeout in
# the tests is sized for tcg. MUXTRA_TEST_ACCEL=hvf|kvm|tcg picks one by
# hand, for example tcg on an Intel Mac to time the slow path. It covers
# the virtual Macs these scripts start themselves; `muxtra build` and
# `muxtra check` (which some tests run) pick their own.
#
# Also checks the tests share (they call the script's own `vm` and `fail`):
#
#   vm_expect_wired_first   the virtual Mac's network cable has its default
#                           routes at metric 100, so a cable comes before
#                           Wi-Fi (600) on a real Mac

vm_qemu_hint() {
  case "$(uname -s)/$(vm_host_arch)" in
    Darwin/x86_64) echo "On an Intel Mac, install it with MacPorts (sudo port install qemu)." ;;
    Darwin/*) echo "Install it with Homebrew (brew install qemu)." ;;
    *) echo "Install QEMU and the UEFI firmware with your package manager (on Debian or Ubuntu: qemu-system-x86 ovmf)." ;;
  esac
}

# x86_64 or arm64. A shell running under Rosetta on Apple silicon says
# x86_64 to uname, so ask the Mac itself.
vm_host_arch() {
  if [ "$(uname -s)" = Darwin ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null)" = 1 ]; then
    echo arm64
  else
    uname -m
  fi
}

vm_pick_accel() {
  local want="${MUXTRA_TEST_ACCEL:-}" built
  if [ -z "$want" ]; then
    want=tcg
    # What this QEMU was built with: a build without hvf or kvm refuses
    # to start with it. (Read whole, so an early grep exit cannot fail
    # the pipe.)
    built="$(qemu-system-x86_64 -accel help 2>/dev/null || true)"
    case "$(uname -s)/$(vm_host_arch)" in
      Darwin/x86_64)
        [ "$(sysctl -n kern.hv_support 2>/dev/null)" = 1 ] && grep -qx hvf <<<"$built" && want=hvf ;;
      Linux/x86_64)
        # Readable and writable: a /dev/kvm that is there but not ours
        # would make QEMU refuse to start.
        [ -r /dev/kvm ] && [ -w /dev/kvm ] && grep -qx kvm <<<"$built" && want=kvm ;;
    esac
  fi
  case "$want" in
    hvf | kvm) vm_accel=(-accel "$want" -cpu host) ;;
    tcg) vm_accel=(-accel tcg -cpu max) ;;
    *)
      echo "MUXTRA_TEST_ACCEL must be hvf, kvm or tcg, not \"$want\"." >&2
      return 1
      ;;
  esac
  vm_accel_name="$want"
}

vm_find_firmware() {
  local share
  share="$(dirname "$(command -v qemu-system-x86_64)")/../share/qemu"
  # QEMU's own copy (Homebrew, MacPorts, a build from source), then
  # Debian/Ubuntu's ovmf package.
  if [ -f "$share/edk2-x86_64-code.fd" ] && [ -f "$share/edk2-i386-vars.fd" ]; then
    vm_code="$share/edk2-x86_64-code.fd" vm_vars="$share/edk2-i386-vars.fd"
  elif [ -f /usr/share/OVMF/OVMF_CODE_4M.fd ] && [ -f /usr/share/OVMF/OVMF_VARS_4M.fd ]; then
    vm_code=/usr/share/OVMF/OVMF_CODE_4M.fd vm_vars=/usr/share/OVMF/OVMF_VARS_4M.fd
  else
    echo "No UEFI firmware for QEMU found next to $(command -v qemu-system-x86_64). $(vm_qemu_hint)" >&2
    return 1
  fi
}

# Every default route (IPv4 from DHCP, IPv6 from QEMU's router
# advertisements) is on the cable, at metric 100. Waits up to a minute for
# both: a router advertisement can come a little after SSH answers.
vm_expect_wired_first() {
  local until=$((SECONDS + 60)) v4 v6 ok='NF && $1 == "default" { for (i = 1; i < NF; i++) if ($i == "metric") m = $(i + 1); if (m != 100) bad = 1; n++; m = "" } END { exit !(n && !bad) }'
  while :; do
    v4="$(vm 'ip -4 route show default' || true)"
    v6="$(vm 'ip -6 route show default' || true)"
    if awk "$ok" <<<"$v4" && awk "$ok" <<<"$v6"; then
      printf 'Default routes on the cable, metric 100:\n%s\n%s\n' "$v4" "$v6"
      return 0
    fi
    [ $SECONDS -lt $until ] || fail "The cable's default routes should have metric 100 (a cable before Wi-Fi). IPv4: ${v4:-none}. IPv6: ${v6:-none}."
    sleep 3
  done
}

if ! command -v qemu-system-x86_64 >/dev/null; then
  echo "qemu-system-x86_64 is not on PATH. $(vm_qemu_hint) Or add its folder to PATH." >&2
  exit 1
fi
vm_pick_accel || exit 1
vm_find_firmware || exit 1
