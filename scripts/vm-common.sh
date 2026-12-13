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
# hand, for example tcg on an Intel Mac to time the slow path.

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
  local want="${MUXTRA_TEST_ACCEL:-}"
  if [ -z "$want" ]; then
    want=tcg
    case "$(uname -s)/$(vm_host_arch)" in
      Darwin/x86_64)
        [ "$(sysctl -n kern.hv_support 2>/dev/null)" = 1 ] && want=hvf ;;
      Linux/x86_64)
        # Readable and writable: a /dev/kvm that is there but not ours
        # would make QEMU refuse to start.
        [ -r /dev/kvm ] && [ -w /dev/kvm ] && want=kvm ;;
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

if ! command -v qemu-system-x86_64 >/dev/null; then
  echo "qemu-system-x86_64 is not on PATH. $(vm_qemu_hint) Or add its folder to PATH." >&2
  exit 1
fi
vm_pick_accel || exit 1
vm_find_firmware || exit 1
