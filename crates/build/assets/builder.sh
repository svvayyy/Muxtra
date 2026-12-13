#!/bin/bash
# Muxtra builder. Runs as root inside the hidden builder VM.
#
# Reads the settings in config.sh (written by `muxtra build` from
# muxtra.toml) and turns the blank disk with serial "muxtra-out" into a
# bootable Debian system for an Intel Mac.
#
# Lines starting with MUXTRA-STEP are progress markers that `muxtra build`
# reads from the serial console. Keep them stable.
#
# With FAMILY set (intel or t2), it builds a ready-made image for a whole
# family of Macs instead: no user, keys, name or Wi-Fi in it, a placeholder
# for the settings the installer writes on the boot partition, and the
# first-start setup that applies them (/usr/lib/muxtra/setup). What may not
# be shared built is left out: Claude Code is downloaded at the first start,
# and Broadcom's wl driver is built there from Debian's source package.

set -euo pipefail
shopt -s nullglob

here="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=/dev/null
source "$here/config.sh"

OUT=/dev/disk/by-id/virtio-muxtra-out
TARGET=/mnt/muxtra
TOTAL_STEPS=7
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8

step() { echo "MUXTRA-STEP $1/$TOTAL_STEPS $2"; }
in_target() { chroot "$TARGET" /usr/bin/env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin \
  DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8 HOME=/root \
  SYSTEMD_RELAX_ESP_CHECKS=1 "$@"; }
apt_target() { in_target apt-get -o Dpkg::Use-Pty=0 -o APT::Install-Recommends=0 "$@"; }

cleanup() {
  for m in "$TARGET/boot/efi" "$TARGET/home" "$TARGET/dev/pts" "$TARGET/dev" \
           "$TARGET/proc" "$TARGET/sys" "$TARGET/run" "$TARGET"; do
    mountpoint -q "$m" && umount -l "$m" || true
  done
}
trap cleanup EXIT

# ---------------------------------------------------------------------------
step 1 "Preparing the builder"
apt-get -o Dpkg::Use-Pty=0 update -qq
builder_packages=(mmdebstrap dosfstools gdisk e2fsprogs parted)
if [ "$(dpkg --print-architecture)" != amd64 ]; then
  # Intel programs run through emulation, only while building.
  builder_packages+=(qemu-user-static binfmt-support arch-test)
fi
apt-get -o Dpkg::Use-Pty=0 install -y -qq --no-install-recommends "${builder_packages[@]}" >/dev/null
if [ "$(dpkg --print-architecture)" != amd64 ]; then
  systemctl restart systemd-binfmt 2>/dev/null || update-binfmts --enable qemu-x86_64 || true
  test -e /proc/sys/fs/binfmt_misc/qemu-x86_64 || { echo "Could not set up Intel emulation in the builder." >&2; exit 1; }
fi
test -b "$OUT" || { echo "The output disk is missing from the builder." >&2; exit 1; }

# ---------------------------------------------------------------------------
step 2 "Laying out the disk"
# EFI, two system slots (A runs now, B is for safe updates later), and home.
sgdisk --zap-all "$OUT" >/dev/null
sgdisk \
  -n1:0:+512M     -t1:ef00 -c1:muxtra-efi \
  -n2:0:+"$ROOT_SIZE" -t2:8304 -c2:muxtra-root-a \
  -n3:0:+"$ROOT_SIZE" -t3:8304 -c3:muxtra-root-b \
  -n4:0:0         -t4:8302 -c4:muxtra-home \
  "$OUT" >/dev/null
partprobe "$OUT" || true
udevadm settle
mkfs.vfat -F 32 -n MUXTRA "$OUT-part1" >/dev/null
mkfs.ext4 -q -F -L muxtra-root-a "$OUT-part2"
mkfs.ext4 -q -F -L muxtra-root-b "$OUT-part3"
mkfs.ext4 -q -F -L muxtra-home "$OUT-part4"

mkdir -p "$TARGET"
mount "$OUT-part2" "$TARGET"
rmdir "$TARGET/lost+found"

# ---------------------------------------------------------------------------
step 3 "Installing Debian $DEBIAN"
mmdebstrap --quiet --arch=amd64 --variant=minbase \
  --components="main contrib non-free non-free-firmware" \
  --include="$(IFS=,; echo "${PACKAGES[*]}")" \
  "$DEBIAN" "$TARGET" \
  "deb http://deb.debian.org/debian $DEBIAN main contrib non-free non-free-firmware" \
  "deb http://deb.debian.org/debian $DEBIAN-updates main contrib non-free non-free-firmware" \
  "deb http://security.debian.org/debian-security $DEBIAN-security main contrib non-free non-free-firmware"

mount --bind /dev "$TARGET/dev"
mount --bind /dev/pts "$TARGET/dev/pts"
mount -t proc proc "$TARGET/proc"
mount -t sysfs sys "$TARGET/sys"
mount -t tmpfs tmpfs "$TARGET/run"
mkdir -p "$TARGET/boot/efi"
mount -o umask=0077 "$OUT-part1" "$TARGET/boot/efi"
if [ -n "$FAMILY" ]; then
  # The settings placeholder is the first file on the empty boot
  # partition, so it sits in one piece: the installer can write the
  # settings into an image by finding it, without a FAT driver.
  # It names the family, so a ready-made image for the wrong Mac is
  # refused before it is installed.
  install -d "$TARGET/boot/efi/muxtra/setup"
  magic="muxtra-setup-placeholder 1 $FAMILY"
  { printf '%s\n' "$magic"; head -c $((65536 - ${#magic} - 2)) /dev/zero | tr '\0' ' '; printf '\n'; } \
    > "$TARGET/boot/efi/muxtra/setup/settings"
  [ "$(stat -c %s "$TARGET/boot/efi/muxtra/setup/settings")" = 65536 ] \
    || { echo "The settings placeholder came out the wrong size." >&2; exit 1; }
  sync
  blockdev --flushbufs "$OUT-part1"
  at=$(grep -obUa "$magic" "$OUT-part1" | head -n 1 | cut -d: -f1)
  [ -n "$at" ] && dd if="$OUT-part1" iflag=skip_bytes,count_bytes skip="$at" count=65536 status=none \
    | cmp -s - "$TARGET/boot/efi/muxtra/setup/settings" \
    || { echo "The settings placeholder is not in one piece on the boot partition." >&2; exit 1; }
fi
mount "$OUT-part4" "$TARGET/home"
rmdir "$TARGET/home/lost+found"
# DNS for the build. The final link to systemd-resolved is set in step 7.
rm -f "$TARGET/etc/resolv.conf"
cp /etc/resolv.conf "$TARGET/etc/resolv.conf"

# ---------------------------------------------------------------------------
step 4 "Adding modules: ${MODULE_LABEL}"
# Firmware and microcode this Mac model needs.
extra=("${HW_PACKAGES[@]}")
if [ -n "$NODE_MAJOR" ]; then
  install -d -m 0755 "$TARGET/etc/apt/keyrings"
  curl -fsSL https://deb.nodesource.com/gpgkey/nodesource-repo.gpg.key \
    | in_target gpg --dearmor -o /etc/apt/keyrings/nodesource.gpg
  echo "deb [signed-by=/etc/apt/keyrings/nodesource.gpg] https://deb.nodesource.com/node_${NODE_MAJOR}.x nodistro main" \
    > "$TARGET/etc/apt/sources.list.d/nodesource.list"
  extra+=(nodejs libatomic1)
fi
if [ "$WITH_TAILSCALE" = 1 ]; then
  curl -fsSL "https://pkgs.tailscale.com/stable/debian/$DEBIAN.noarmor.gpg" \
    -o "$TARGET/usr/share/keyrings/tailscale-archive-keyring.gpg"
  curl -fsSL "https://pkgs.tailscale.com/stable/debian/$DEBIAN.tailscale-keyring.list" \
    -o "$TARGET/etc/apt/sources.list.d/tailscale.list"
  extra+=(tailscale)
fi
if [ ${#extra[@]} -gt 0 ]; then
  apt_target update -qq
  apt_target install -y -qq "${extra[@]}" >/dev/null
fi
if [ "$FAMILY" = intel ]; then
  # Broadcom's wl driver (BCM4360 and friends) may not be shared built.
  # Debian's source package, DKMS and the kernel headers go in as packages,
  # not installed: the first start installs and builds them on the Macs
  # that need wl.
  apt_target update -qq
  install -d "$TARGET/var/cache/muxtra/wl"
  apt_target install --download-only -y -qq -o Dir::Cache::Archives=/var/cache/muxtra/wl \
    broadcom-sta-dkms linux-headers-amd64 >/dev/null
  rm -rf "$TARGET/var/cache/muxtra/wl/partial" "$TARGET/var/cache/muxtra/wl/lock"
  ls "$TARGET"/var/cache/muxtra/wl/broadcom-sta-dkms_*.deb >/dev/null 2>&1 \
    || { echo "Could not fetch Broadcom's Wi-Fi driver source for the image." >&2; exit 1; }
fi
# T2 Macs: t2bce, the driver stack for everything behind the T2 chip
# (keyboard, trackpad, camera, audio). Built with DKMS for Debian's own
# kernel, so kernel updates rebuild it.
if [ "$WITH_T2BCE" = 1 ]; then
  t2bce_version="${T2BCE_COMMIT:0:7}"
  t2bce_src="/usr/src/t2bce-$t2bce_version"
  curl -fsSL "https://codeload.github.com/deqrocks/t2bce/tar.gz/$T2BCE_COMMIT" -o /tmp/t2bce.tgz \
    || { echo "Could not download t2bce, the T2 keyboard and trackpad driver. Check this Mac's internet connection and build again." >&2; exit 1; }
  echo "$T2BCE_SHA256  /tmp/t2bce.tgz" | sha256sum --check --quiet --status \
    || { echo "The t2bce download did not match its checksum, so it was not used." >&2; exit 1; }
  install -d "$TARGET$t2bce_src"
  tar -xzf /tmp/t2bce.tgz -C "$TARGET$t2bce_src" --strip-components=1
  # Its modules depend on each other: each one is built with the symbols of
  # the ones before it.
  cat > "$TARGET$t2bce_src/muxtra-build.sh" <<'EOF'
#!/bin/sh
set -e
k="$1"; here="$(pwd)"
dma="$here/t2bce_dma/Module.symvers"; core="$here/t2bce_core/Module.symvers"
make -C t2bce_dma KVERSION="$k"
make -C t2bce_core KVERSION="$k" T2BCE_DMA_SRC=../t2bce_dma KBUILD_EXTRA_SYMBOLS="$dma"
make -C t2bce_vhci KVERSION="$k" T2BCE_CORE_SRC=../t2bce_core KBUILD_EXTRA_SYMBOLS="$dma $core"
make -C t2bce_audio KVERSION="$k" T2BCE_CORE_SRC=../t2bce_core KBUILD_EXTRA_SYMBOLS="$dma $core"
EOF
  {
    echo "PACKAGE_NAME=\"t2bce\""
    echo "PACKAGE_VERSION=\"$t2bce_version\""
    echo 'MAKE[0]="sh muxtra-build.sh ${kernelver}"'
    echo 'CLEAN="true"'
    i=0
    for m in t2bce_dma t2bce_core t2bce_vhci t2bce_audio; do
      echo "BUILT_MODULE_NAME[$i]=\"$m\""
      echo "BUILT_MODULE_LOCATION[$i]=\"$m\""
      echo "DEST_MODULE_LOCATION[$i]=\"/updates/dkms\""
      i=$((i + 1))
    done
    echo 'AUTOINSTALL="yes"'
  } > "$TARGET$t2bce_src/dkms.conf"
  in_target dkms add -m t2bce -v "$t2bce_version" >/dev/null
fi

# Drivers that are built from source (like Broadcom's wl) must be built for
# the image's own kernel, not the builder's.
if [ -x "$TARGET/usr/sbin/dkms" ]; then
  for kernel in "$TARGET"/lib/modules/*; do
    in_target dkms autoinstall -k "$(basename "$kernel")" >/dev/null
  done
  case " ${extra[*]} " in
    *" broadcom-sta-dkms "*)
      find "$TARGET/lib/modules" -name 'wl.ko*' | grep -q . \
        || { echo "Broadcom's Wi-Fi driver (wl) did not build for this kernel." >&2; exit 1; }
      ;;
  esac
  if [ "$WITH_T2BCE" = 1 ]; then
    find "$TARGET/lib/modules" -name 't2bce_vhci.ko*' | grep -q . \
      || { echo "t2bce, the T2 keyboard and trackpad driver, did not build for this kernel." >&2; exit 1; }
  fi
fi

# Apple's Wi-Fi firmware for T2 Macs, copied by `muxtra firmware` from the
# Mac's own macOS and handed over on the setup disc. Never downloaded.
if [ -n "$APPLE_FIRMWARE" ]; then
  seed_dev=$(blkid -L cidata || blkid -L CIDATA || echo /dev/sr0)
  install -d /run/muxtra-seed "$TARGET/lib/firmware/brcm"
  mount -o ro "$seed_dev" /run/muxtra-seed
  fw=$(ls /run/muxtra-seed | grep -i '^firmware\.tar$' | head -1 || true)
  [ -n "$fw" ] || { echo "Apple's Wi-Fi firmware is missing from the setup disc." >&2; exit 1; }
  tar -xf "/run/muxtra-seed/$fw" -C "$TARGET/lib/firmware/brcm"
  umount /run/muxtra-seed
fi
if [ -n "$TAILSCALE_SERVER" ]; then
  install -d "$TARGET/etc/muxtra"
  printf '%s\n' "$TAILSCALE_SERVER" > "$TARGET/etc/muxtra/tailscale-server"
fi

# ---------------------------------------------------------------------------
step 5 "Setting up $HOST_NAME"
echo "$HOST_NAME" > "$TARGET/etc/hostname"
cat > "$TARGET/etc/hosts" <<EOF
127.0.0.1 localhost
127.0.1.1 $HOST_NAME
::1 localhost ip6-localhost ip6-loopback
EOF
cat > "$TARGET/etc/fstab" <<'EOF'
# The root slot (A or B) comes from the kernel command line. /dev/muxtra/
# only holds partitions of the drive this Mac started from (see
# /etc/udev/rules.d/61-muxtra.rules).
/dev/muxtra/muxtra-efi   /boot/efi  vfat  umask=0077          0 2
# x-systemd.growfs: home grows to fill whatever drive Muxtra lands on.
/dev/muxtra/muxtra-home  /home      ext4  defaults,noatime,x-systemd.growfs  0 2
EOF
# Whether a part on the boot partition is locked, and whether the SSH
# settings are.
locks_esp=0 locks_ssh=0
for l in "${LOCKED[@]}"; do
  case "$l" in
    kernel|bootloader) locks_esp=1 ;;
    ssh) locks_ssh=1 ;;
  esac
done
if [ "$locks_esp" = 1 ]; then
  # A locked kernel or bootloader: the boot partition stays read-only, and
  # only muxtra-slot opens it, for its own writes (see muxtra-slot).
  sed -i 's|^\(/dev/muxtra/muxtra-efi .*vfat  *\)umask=0077 |\1umask=0077,ro |' "$TARGET/etc/fstab"
  grep -q 'umask=0077,ro ' "$TARGET/etc/fstab" || { echo "Could not make the boot partition read-only." >&2; exit 1; }
fi

# More than one Muxtra drive can be plugged in at once (a USB stick next
# to an installed drive), with the same partition names. Everything comes
# from the drive the Mac started from: systemd-boot tells the initramfs
# which boot partition it used, the initramfs picks root on that drive and
# notes the drive in /run/muxtra/boot-disk, and udev links that drive's
# partitions into /dev/muxtra/.
install -d "$TARGET/usr/lib/muxtra" "$TARGET/etc/udev/rules.d" \
  "$TARGET/etc/initramfs-tools/hooks" "$TARGET/etc/initramfs-tools/scripts/local-top"
cat > "$TARGET/usr/lib/muxtra/on-boot-disk" <<'EOF'
#!/bin/sh
# For udev: succeeds if partition $1 is on the drive Muxtra started from,
# or if that drive is not known.
[ -r /run/muxtra/boot-disk ] || exit 0
. /run/muxtra/boot-disk
disk=$(readlink -f "/sys/class/block/$1/..")
[ "${disk##*/}" = "$DISK" ]
EOF
chmod 0755 "$TARGET/usr/lib/muxtra/on-boot-disk"
cat > "$TARGET/etc/udev/rules.d/61-muxtra.rules" <<'EOF'
# /dev/muxtra/<name>: Muxtra's partitions on the drive this Mac started from.
SUBSYSTEM=="block", ENV{DEVTYPE}=="partition", ENV{PARTNAME}=="muxtra-*", PROGRAM="/usr/lib/muxtra/on-boot-disk %k", SYMLINK+="muxtra/$env{PARTNAME}"
EOF
cat > "$TARGET/etc/initramfs-tools/hooks/muxtra-boot-disk" <<'EOF'
#!/bin/sh
case "$1" in prereqs) exit 0 ;; esac
. /usr/share/initramfs-tools/hook-functions
manual_add_modules efivarfs
copy_exec /usr/bin/tr
# For muxtra.name= (installs from macOS, which cannot name partitions).
copy_exec /usr/sbin/sfdisk
copy_exec /usr/sbin/blockdev
# For muxtra.grow-home (moving home after a whole-drive install).
copy_exec /usr/bin/dd
copy_exec /usr/sbin/e2fsck
copy_exec /usr/sbin/resize2fs
EOF
chmod 0755 "$TARGET/etc/initramfs-tools/hooks/muxtra-boot-disk"
cat > "$TARGET/etc/initramfs-tools/scripts/local-top/muxtra-boot-disk" <<'EOF'
#!/bin/sh
# Starts the system slot on the drive the Mac started from, not one on
# another Muxtra drive that happens to be plugged in.
case "$1" in prereqs) exit 0 ;; esac
# An install from macOS cannot name partitions, so it passes
# muxtra.name=PARTUUID:NAME:TYPE,... and they are named here, once, before
# anything looks for them by name.
for word in $(cat /proc/cmdline); do
  case "$word" in muxtra.name=*) names="${word#muxtra.name=}" ;; esac
done
if [ -n "${names:-}" ]; then
  renamed=""
  IFS_SAVE="$IFS"; IFS=','
  for item in $names; do
    IFS="$IFS_SAVE"
    uuid="${item%%:*}"; rest="${item#*:}"; label="${rest%%:*}"; type="${rest#*:}"
    # Naming a partition makes the kernel read the table again, and udev
    # takes the partitions away and back for a moment: wait until this one
    # is really there.
    udevadm settle --timeout=10 >/dev/null 2>&1 || true
    i=0 part=""
    while [ $i -lt 30 ]; do
      part=$(readlink -f "/dev/disk/by-partuuid/$uuid" 2>/dev/null) || part=""
      part=${part##*/}
      [ -n "$part" ] && [ -r "/sys/class/block/$part/partition" ] && [ -r "/sys/class/block/$part/uevent" ] && break
      part=""
      sleep 1
      i=$((i + 1))
    done
    [ -n "$part" ] || continue
    disk=$(readlink -f "/sys/class/block/$part/.."); disk=${disk##*/}
    num=$(cat "/sys/class/block/$part/partition")
    current=""
    while IFS='=' read -r key value; do [ "$key" = PARTNAME ] && current="$value"; done < "/sys/class/block/$part/uevent"
    if [ "$current" != "$label" ]; then
      sfdisk --quiet --part-label "/dev/$disk" "$num" "$label" >/dev/null 2>&1 || true
      [ -n "$type" ] && sfdisk --quiet --part-type "/dev/$disk" "$num" "$type" >/dev/null 2>&1 || true
      renamed="$disk"
    fi
    IFS=','
  done
  IFS="$IFS_SAVE"
  if [ -n "$renamed" ]; then
    blockdev --rereadpt "/dev/$renamed" 2>/dev/null || true
    udevadm trigger --subsystem-match=block --action=add
    udevadm settle --timeout=10 || true
  fi
fi

want="${ROOT#PARTLABEL=}"
case "$want" in muxtra-root-a|muxtra-root-b) ;; *) exit 0 ;; esac
vars=/sys/firmware/efi/efivars
var="$vars/LoaderDevicePartUUID-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f"
modprobe -q efivarfs 2>/dev/null
[ -e "$var" ] || mount -t efivarfs efivarfs "$vars" 2>/dev/null
[ -e "$var" ] || exit 0
esp=$(tr -cd '0-9A-Fa-f-' < "$var" | tr 'A-F' 'a-f')
[ -n "$esp" ] || exit 0
# USB drives can take a few seconds to show up.
i=0
while [ ! -e "/dev/disk/by-partuuid/$esp" ] && [ $i -lt 30 ]; do
  sleep 1
  i=$((i + 1))
done
[ -e "/dev/disk/by-partuuid/$esp" ] || exit 0
part=$(readlink -f "/dev/disk/by-partuuid/$esp")
disk=$(readlink -f "/sys/class/block/${part##*/}/..")
disk=${disk##*/}
for p in /sys/class/block/"$disk"/"$disk"*; do
  [ -r "$p/uevent" ] || continue
  while IFS='=' read -r key value; do
    if [ "$key" = PARTNAME ] && [ "$value" = "$want" ]; then
      mkdir -p /run/muxtra
      echo "DISK=$disk" > /run/muxtra/boot-disk
      echo "ROOT=/dev/${p##*/}" >> /conf/param.conf
      exit 0
    fi
  done < "$p/uevent"
done
exit 0
EOF
chmod 0755 "$TARGET/etc/initramfs-tools/scripts/local-top/muxtra-boot-disk"
# After a whole-drive install, macOS's old space is at the front of the
# drive and home sits behind the system slots. With muxtra.grow-home (set by
# take-whole-drive), home moves into that space and grows to fill it, here,
# before anything is mounted. Every step can be repeated: the old home stays
# until the new one is complete.
cat > "$TARGET/etc/initramfs-tools/scripts/local-top/muxtra-grow-home" <<'EOF'
#!/bin/sh
case "$1" in prereqs) echo muxtra-boot-disk; exit 0 ;; esac
grow=""
for word in $(cat /proc/cmdline); do
  [ "$word" = muxtra.grow-home ] && grow=1
done
[ -n "$grow" ] || exit 0
[ -r /run/muxtra/boot-disk ] || exit 0
. /run/muxtra/boot-disk
[ -n "${DISK:-}" ] || exit 0
say() { echo "muxtra: $*"; }
# part NAME: the partition with that name on the boot drive (like nvme0n1p6).
part() {
  for p in /sys/class/block/"$DISK"/"$DISK"*; do
    [ -r "$p/uevent" ] || continue
    while IFS='=' read -r key value; do
      if [ "$key" = PARTNAME ] && [ "$value" = "$1" ]; then echo "${p##*/}"; return 0; fi
    done < "$p/uevent"
  done
  return 1
}
reread() {
  blockdev --rereadpt "/dev/$DISK" 2>/dev/null || true
  udevadm trigger --subsystem-match=block --action=add
  udevadm settle --timeout=10 || true
}
num() { cat "/sys/class/block/$1/partition"; }
# Start in 512-byte sectors, as sysfs counts.
start() { cat "/sys/class/block/$1/start"; }
HOME_TYPE=933AC7E1-2EB4-4F13-B844-0E14E2AEF915
efi=$(part muxtra-efi) || exit 0
home=$(part muxtra-home) || home=""
new=$(part muxtra-home-next) || new=""
# Already done.
if [ -n "$home" ] && [ -z "$new" ] && [ "$(start "$home")" -lt "$(start "$efi")" ]; then exit 0; fi
if [ -n "$home" ]; then
  if [ -z "$new" ]; then
    # Nothing may sit in front of Muxtra's boot partition any more.
    for p in /sys/class/block/"$DISK"/"$DISK"*; do
      [ -r "$p/start" ] || continue
      if [ "$(cat "$p/start")" -lt "$(start "$efi")" ]; then
        say "Something is still in front of Muxtra on this drive, so home stays where it is."
        exit 0
      fi
    done
    lbs=$(cat "/sys/block/$DISK/queue/logical_block_size")
    align=$((1048576 / lbs))
    first=$align
    end=$(($(start "$efi") * 512 / lbs))
    size=$(((end - first) / align * align))
    if [ $((size * lbs)) -le $(($(cat "/sys/class/block/$home/size") * 512)) ]; then
      say "The free space is smaller than home, so home stays where it is."
      exit 0
    fi
    say "Moving home into the space macOS had."
    echo "start=$first, size=$size, type=$HOME_TYPE, name=muxtra-home-next" \
      | sfdisk --quiet --append --no-reread "/dev/$DISK" >/dev/null 2>&1 \
      || { say "Could not make the new home partition; home stays where it is."; exit 0; }
    reread
    new=$(part muxtra-home-next) || { say "The new home partition did not show up."; exit 0; }
  fi
  # Plain options only: the initramfs may have klibc's small dd.
  dd if="/dev/$home" of="/dev/$new" bs=1048576 2>/dev/null \
    || { say "Copying home failed; the old home is still in use."; exit 0; }
  blockdev --flushbufs "/dev/$new" 2>/dev/null || true
  e2fsck -fy "/dev/$new" >/dev/null 2>&1
  [ $? -lt 4 ] || { say "The copied home has errors; the old home is still in use."; exit 0; }
  resize2fs "/dev/$new" >/dev/null 2>&1 || { say "Could not grow home; the old home is still in use."; exit 0; }
  # Partition numbers stay the same when another partition is removed, but
  # removing one re-reads the table and the devices vanish for a moment, so
  # note the number first.
  newnum=$(num "$new")
  sfdisk --quiet --delete "/dev/$DISK" "$(num "$home")" >/dev/null 2>&1 \
    || { say "Could not remove the old home."; exit 0; }
  udevadm settle --timeout=10 || true
fi
[ -n "$new" ] || exit 0
if [ -z "${newnum:-}" ]; then
  i=0
  while [ ! -r "/sys/class/block/$new/partition" ] && [ $i -lt 10 ]; do sleep 1; i=$((i + 1)); done
  newnum=$(num "$new") || exit 0
fi
# The new home is complete and the old one is gone: give it home's name,
# and check that it took (a home with no name would not be mounted).
for try in 1 2 3; do
  sfdisk --quiet --part-label "/dev/$DISK" "$newnum" muxtra-home >/dev/null 2>&1 || true
  reread
  if part muxtra-home >/dev/null; then
    say "Home now fills the space macOS had."
    exit 0
  fi
  sleep 2
done
say "Could not name the new home. The next start tries again."
exit 0
EOF
chmod 0755 "$TARGET/etc/initramfs-tools/scripts/local-top/muxtra-grow-home"

# The account. A ready-made image has none: its first start makes it.
if [ -n "$USER_NAME" ]; then
in_target useradd --create-home --shell /bin/bash --groups sudo "$USER_NAME"
install -d "$TARGET/etc/muxtra"
echo "$USER_NAME" > "$TARGET/etc/muxtra/user"
if [ -n "$PASSWORD_HASH" ]; then
  in_target usermod --password "$PASSWORD_HASH" "$USER_NAME"
else
  in_target passwd --delete "$USER_NAME" >/dev/null
  # No password: sign in on the Mac's own screen automatically.
  install -d "$TARGET/etc/systemd/system/getty@tty1.service.d"
  cat > "$TARGET/etc/systemd/system/getty@tty1.service.d/muxtra-autologin.conf" <<EOF
[Service]
ExecStart=
ExecStart=-/sbin/agetty --autologin $USER_NAME --noclear %I \$TERM
EOF
fi
if [ "$SUDO_PASSWORD" = 0 ]; then
  echo "$USER_NAME ALL=(ALL) NOPASSWD:ALL" > "$TARGET/etc/sudoers.d/muxtra"
  chmod 0440 "$TARGET/etc/sudoers.d/muxtra"
fi
fi

# SSH: keys only, and every Mac gets its own host keys on first boot.
if [ "$WITH_SSH" = 1 ]; then
  if [ -n "$USER_NAME" ]; then
    home="$TARGET/home/$USER_NAME"
    install -d -m 0700 "$home/.ssh"
    printf '%s\n' "${SSH_KEYS[@]}" > "$home/.ssh/authorized_keys"
    chmod 0600 "$home/.ssh/authorized_keys"
    in_target chown -R "$USER_NAME:$USER_NAME" "/home/$USER_NAME/.ssh"
  fi
  cat > "$TARGET/etc/ssh/sshd_config.d/muxtra.conf" <<'EOF'
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin no
EOF
  if [ "$locks_ssh" = 1 ]; then
    # SSH settings locked (boot.locked has "ssh"), so nothing on the Mac
    # can lock the person out: the SSH server reads only Muxtra's own
    # settings, and always takes the keys from muxtra.toml from a file of
    # Muxtra's, next to the user's own ~/.ssh/authorized_keys. muxtra-slot
    # makes these files unchangeable at every start (see muxtra-slot).
    install -d -m 0755 "$TARGET/etc/muxtra/ssh/authorized_keys"
    if [ -n "$USER_NAME" ]; then
      printf '%s\n' "${SSH_KEYS[@]}" > "$TARGET/etc/muxtra/ssh/authorized_keys/$USER_NAME"
      chmod 0644 "$TARGET/etc/muxtra/ssh/authorized_keys/$USER_NAME"
    fi
    cat > "$TARGET/etc/muxtra/ssh/sshd_config" <<'EOF'
# Muxtra: the SSH server's settings. They are locked in muxtra.toml
# (boot.locked has "ssh"), so the SSH server reads only this file, not
# /etc/ssh/sshd_config or /etc/ssh/sshd_config.d/. The keys from
# muxtra.toml are in /etc/muxtra/ssh/authorized_keys/; keys added to
# ~/.ssh/authorized_keys work too. To change any of it on purpose, run
# `muxtra unlock ssh` on your own Mac first.
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin no
PubkeyAuthentication yes
AuthorizedKeysFile /etc/muxtra/ssh/authorized_keys/%u .ssh/authorized_keys
UsePAM yes
X11Forwarding yes
PrintMotd no
AcceptEnv LANG LC_* COLORTERM NO_COLOR
Subsystem sftp /usr/lib/openssh/sftp-server
EOF
    chmod 0644 "$TARGET/etc/muxtra/ssh/sshd_config"
    printf '%s\n' "# The SSH settings are locked in muxtra.toml, so the SSH server reads" \
      "# /etc/muxtra/ssh/sshd_config instead of this folder." \
      | cat - "$TARGET/etc/ssh/sshd_config.d/muxtra.conf" > "$TARGET/etc/ssh/sshd_config.d/muxtra.conf.new"
    mv "$TARGET/etc/ssh/sshd_config.d/muxtra.conf.new" "$TARGET/etc/ssh/sshd_config.d/muxtra.conf"
    install -d "$TARGET/etc/systemd/system/ssh.service.d"
    # Empty lines reset Debian's own: no /etc/default/ssh options and no
    # "do not run" file can change how the SSH server starts.
    cat > "$TARGET/etc/systemd/system/ssh.service.d/muxtra-locks.conf" <<'EOF'
# Muxtra: the SSH settings are locked in muxtra.toml, so the SSH server
# starts with /etc/muxtra/ssh/sshd_config and nothing else.
[Unit]
ConditionPathExists=

[Service]
EnvironmentFile=
ExecStartPre=
ExecStartPre=/usr/sbin/sshd -t -f /etc/muxtra/ssh/sshd_config
ExecStart=
ExecStart=/usr/sbin/sshd -D -f /etc/muxtra/ssh/sshd_config
ExecReload=
ExecReload=/usr/sbin/sshd -t -f /etc/muxtra/ssh/sshd_config
ExecReload=/bin/kill -HUP $MAINPID
EOF
    # (sshd -t wants its runtime folder, which systemd makes on the Mac.)
    install -d -m 0755 "$TARGET/run/sshd"
    in_target /usr/sbin/sshd -t -f /etc/muxtra/ssh/sshd_config \
      || { echo "Muxtra's locked SSH settings did not pass the SSH server's own check." >&2; exit 1; }
  fi
  rm -f "$TARGET"/etc/ssh/ssh_host_*
  cat > "$TARGET/etc/systemd/system/muxtra-ssh-host-keys.service" <<'EOF'
[Unit]
Description=Create this Mac's own SSH host keys
Before=ssh.service
ConditionPathExists=!/etc/ssh/ssh_host_ed25519_key

[Service]
Type=oneshot
ExecStart=/usr/bin/ssh-keygen -A

[Install]
WantedBy=multi-user.target
EOF
  in_target systemctl enable muxtra-ssh-host-keys.service >/dev/null
fi

# Coding agents, installed for the user. They update themselves later, in
# the user's own home folder.
user_home="$TARGET/home/$USER_NAME"
agent_failed() {
  [ -s /tmp/agent-install.log ] && tail -5 /tmp/agent-install.log >&2
  echo "$1" >&2
  exit 1
}

# Claude Code: the same steps as its official installer (claude.ai/install.sh):
# the latest version, checked against its published checksum, put where the
# native install puts it. The installer's last step runs Claude itself, which
# crashes under the Intel emulation used to build on Apple Silicon, so those
# few file steps are done here instead.
install_claude_code() {
  local base=https://downloads.claude.ai/claude-code-releases version sum dest
  version=$(curl -fsSL "$base/latest") \
    || agent_failed "Could not reach Claude Code's download server. Check this Mac's internet connection and build again."
  [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+ ]] \
    || agent_failed "Claude Code's download server answered with something that is not a version number."
  sum=$(curl -fsSL "$base/$version/manifest.json" | tr -d '\n\r\t ' \
    | grep -o '"linux-x64":{[^{}]*"checksum":"[a-f0-9]\{64\}"' | grep -o '[a-f0-9]\{64\}') \
    || agent_failed "Could not read the checksum for Claude Code $version."
  dest="$user_home/.local/share/claude/versions/$version"
  install -d "$user_home/.local/share/claude/versions" "$user_home/.local/bin"
  curl -fsSL "$base/$version/linux-x64/claude" -o "$dest" \
    || agent_failed "Downloading Claude Code $version failed. Check this Mac's internet connection and build again."
  echo "$sum  $dest" | sha256sum --check --quiet --status \
    || { rm -f "$dest"; agent_failed "Claude Code $version did not match its published checksum, so it was not installed."; }
  chmod 0755 "$dest"
  ln -sfn "/home/$USER_NAME/.local/share/claude/versions/$version" "$user_home/.local/bin/claude"
  [ -e "$user_home/.claude.json" ] || printf '{\n  "installMethod": "native"\n}\n' > "$user_home/.claude.json"
  chmod 0600 "$user_home/.claude.json"
  in_target chown -R "$USER_NAME:$USER_NAME" "/home/$USER_NAME/.local" "/home/$USER_NAME/.claude.json"
}

# Codex: its official installer, run as the user.
install_codex() {
  in_target runuser -u "$USER_NAME" -- env HOME="/home/$USER_NAME" \
    PATH="/home/$USER_NAME/.local/bin:/usr/local/bin:/usr/bin:/bin" \
    sh -c "curl -fsSL https://chatgpt.com/codex/install.sh | sh" > /tmp/agent-install.log 2>&1 \
    || agent_failed "Installing Codex failed. Check this Mac's internet connection and build again."
}

# A ready-made image: Codex (Apache-2.0) is installed for a staging home
# by its own installer, and the first start moves it into the user's home.
# Claude Code may not be shared, so the first start downloads it.
stage_codex() {
  local stage=/usr/lib/muxtra/agents/codex
  install -d "$TARGET$stage"
  in_target env HOME="$stage" CODEX_NON_INTERACTIVE=1 PATH="$stage/.local/bin:/usr/local/bin:/usr/bin:/bin" \
    sh -c "curl -fsSL https://chatgpt.com/codex/install.sh | sh" > /tmp/agent-install.log 2>&1 \
    || agent_failed "Installing Codex failed. Check this Mac's internet connection and build again."
  # Its link points at an absolute path inside the image.
  in_target test -x "$stage/.local/bin/codex" || agent_failed "Codex was not installed."
  # The first start copies it as the user.
  chmod -R a+rX "$TARGET$stage"
}
if [ -n "$FAMILY" ]; then
  AGENTS=()
  stage_codex
fi
for agent in "${AGENTS[@]}"; do
  case "$agent" in
    claude-code) install_claude_code; cmd=claude ;;
    codex) install_codex; cmd=codex ;;
    *) echo "Muxtra does not know how to install \"$agent\"." >&2; exit 1 ;;
  esac
  # Checked inside the image, where the link's /home/... target exists.
  in_target test -x "/home/$USER_NAME/.local/bin/$cmd" || agent_failed "$cmd was not installed."
  # Commands run over SSH do not search ~/.local/bin, so link it.
  ln -sf "/home/$USER_NAME/.local/bin/$cmd" "$TARGET/usr/local/bin/$cmd"
done

# Networking: networkd for cables, Avahi so `name.local` works.
# Wired before Wi-Fi: each kind of link gets its own route metric (lower
# wins), for the default routes from DHCP and from IPv6 router
# advertisements alike. Ethernet 100, Thunderbolt 200, Wi-Fi 600. Without
# them, every link got networkd's 1024, and a Mac with a cable and Wi-Fi
# could send everything over Wi-Fi.
install -d "$TARGET/etc/systemd/network"
if [ "$WITH_ETHERNET" = 1 ]; then
  cat > "$TARGET/etc/systemd/network/20-ethernet.network" <<'EOF'
[Match]
Name=en* eth*

[Network]
DHCP=yes

[DHCPv4]
RouteMetric=100

[IPv6AcceptRA]
RouteMetric=100
EOF
fi
if [ "$WITH_THUNDERBOLT" = 1 ]; then
  # A direct cable to another Mac. Both sides pick link-local addresses.
  cat > "$TARGET/etc/systemd/network/30-thunderbolt.network" <<'EOF'
[Match]
Name=thunderbolt*

[Network]
DHCP=yes
LinkLocalAddressing=yes

[DHCPv4]
RouteMetric=200

[IPv6AcceptRA]
RouteMetric=200
EOF
fi
if [ "$WITH_WIFI" = 1 ]; then
  # iwd joins saved networks on its own; networkd gets the address.
  cat > "$TARGET/etc/systemd/network/25-wireless.network" <<'EOF'
[Match]
Name=wl*

[Network]
DHCP=yes

[DHCPv4]
RouteMetric=600

[IPv6AcceptRA]
RouteMetric=600
EOF
  install -d -m 0700 "$TARGET/var/lib/iwd"
  for i in "${!WIFI_FILES[@]}"; do
    printf '%s' "${WIFI_CONFIGS[$i]}" > "$TARGET/var/lib/iwd/${WIFI_FILES[$i]}"
    chmod 0600 "$TARGET/var/lib/iwd/${WIFI_FILES[$i]}"
  done
  in_target systemctl enable iwd >/dev/null
  # Wi-Fi stays awake unless hardware.wifi_power_save is on. A Broadcom
  # chip that dozes misses the address requests (ARP) other machines send,
  # so a Mac that sat idle could not be reached until it sent something
  # itself. Every Wi-Fi interface gets the setting when it appears,
  # including the one iwd makes when it starts; the driver keeps it when
  # the interface goes down and up.
  power_save=off
  [ "$WIFI_POWER_SAVE" = 1 ] && power_save=on
  cat > "$TARGET/etc/udev/rules.d/70-muxtra-wifi-power.rules" <<EOF
# Muxtra: Wi-Fi power saving $power_save (hardware.wifi_power_save in muxtra.toml).
ACTION=="add", SUBSYSTEM=="net", KERNEL=="wl*", RUN+="/usr/sbin/iw dev %k set power_save $power_save"
EOF
fi
if [ "$WITH_BLUETOOTH" = 1 ]; then
  # Bluetooth (hardware.bluetooth). The Broadcom chips in these Macs start
  # from the firmware in their own ROM: no Broadcom patch files are needed
  # or shipped.
  in_target systemctl enable bluetooth.service >/dev/null
fi
in_target systemctl enable systemd-networkd systemd-resolved avahi-daemon >/dev/null
# Never hold up boot waiting for a cable that is not plugged in.
install -d "$TARGET/etc/systemd/system/systemd-networkd-wait-online.service.d"
cat > "$TARGET/etc/systemd/system/systemd-networkd-wait-online.service.d/muxtra.conf" <<'EOF'
[Service]
ExecStart=
ExecStart=/usr/lib/systemd/systemd-networkd-wait-online --any --timeout=15
EOF

if [ "$DEBUG_LOGS" = 1 ]; then
  # Debug builds save logs to the boot partition every minute, where macOS
  # can read them after a restart.
  cat > "$TARGET/usr/local/sbin/muxtra-save-logs" <<'EOF'
#!/bin/sh
d=/boot/efi/muxtra-logs
mkdir -p "$d"
{
  date; uname -a; echo
  ip -br addr; echo
  iw reg get 2>&1; echo
  iwctl station wlan0 show 2>&1; iwctl known-networks list 2>&1; echo
  journalctl -b -u iwd -u systemd-networkd --no-pager 2>&1 | tail -200; echo
  dmesg 2>&1 | grep -iE 'brcm|wlan|cfg80211|ieee80211|firmware' | tail -150
} > "$d/latest.txt" 2>&1
journalctl -b --no-pager > "$d/journal.txt" 2>&1
sync
EOF
  chmod 0755 "$TARGET/usr/local/sbin/muxtra-save-logs"
  cat > "$TARGET/etc/systemd/system/muxtra-save-logs.service" <<'EOF'
[Unit]
Description=Save Muxtra debug logs to the boot partition

[Service]
Type=oneshot
ExecStart=/usr/sbin/muxtra-slot esp-write /usr/local/sbin/muxtra-save-logs
EOF
  cat > "$TARGET/etc/systemd/system/muxtra-save-logs.timer" <<'EOF'
[Unit]
Description=Save Muxtra debug logs every minute

[Timer]
OnBootSec=30s
OnUnitActiveSec=60s

[Install]
WantedBy=timers.target
EOF
  in_target systemctl enable muxtra-save-logs.timer >/dev/null
fi
for service in "${START[@]}"; do
  in_target systemctl enable "$service" >/dev/null
done

# ---------------------------------------------------------------------------
step 6 "Installing the bootloader"
# Two system slots, A and B: an update goes into the slot that is not
# running and gets three tries before the Mac goes back. See muxtra-slot.
install -m 0755 "$here/muxtra-slot" "$TARGET/usr/sbin/muxtra-slot"
# kernel-install keeps one entry per slot instead of one per kernel.
install -d "$TARGET/etc/kernel/install.d"
echo layout=other > "$TARGET/etc/kernel/install.conf"
cat > "$TARGET/etc/kernel/install.d/90-muxtra-slot.install" <<'EOF'
#!/bin/sh
# Muxtra keeps one boot entry per system slot, pointing at its newest kernel.
case "$1" in
  add) exec /usr/sbin/muxtra-slot refresh ;;
  remove) exec /usr/sbin/muxtra-slot refresh --without "$2" ;;
esac
EOF
chmod 0755 "$TARGET/etc/kernel/install.d/90-muxtra-slot.install"
# On the tries of an update (and only then), boot-complete.target needs
# this check to pass before the update counts as working.
cat > "$TARGET/etc/systemd/system/muxtra-health.service" <<'EOF'
[Unit]
Description=Check that this Muxtra system slot works
After=ssh.service local-fs.target
Before=boot-complete.target

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/usr/sbin/muxtra-slot health

[Install]
RequiredBy=boot-complete.target
EOF
# A try that hangs, or lands in the emergency shell, restarts the Mac.
cat > "$TARGET/etc/systemd/system/muxtra-trial-watch.service" <<'EOF'
[Unit]
Description=Restart if the first start of an update is stuck

[Service]
Type=oneshot
ExecStart=/usr/sbin/muxtra-slot give-up
EOF
cat > "$TARGET/etc/systemd/system/muxtra-trial-watch.timer" <<'EOF'
[Unit]
Description=Restart if the first start of an update is stuck

[Timer]
OnBootSec=10min

[Install]
WantedBy=timers.target
EOF
for unit in emergency rescue; do
  install -d "$TARGET/etc/systemd/system/$unit.service.d"
  printf '[Service]\nExecStartPre=-/usr/sbin/muxtra-slot give-up\n' \
    > "$TARGET/etc/systemd/system/$unit.service.d/muxtra-slot.conf"
done
in_target systemctl enable muxtra-health.service muxtra-trial-watch.timer >/dev/null
# After an install next to macOS, the first start makes Muxtra the Mac's
# startup disk (macOS cannot set it), so the Option key is needed once.
cat > "$TARGET/etc/systemd/system/muxtra-startup-disk.service" <<'EOF'
[Unit]
Description=Make Muxtra this Mac's startup disk, once, after an install
ConditionPathExists=/boot/efi/muxtra/make-startup-disk
After=local-fs.target

[Service]
Type=oneshot
# A ready-made image whose first start did not set it up has no way in:
# the Mac keeps starting what it started before.
ExecCondition=/usr/lib/muxtra/setup ready
ExecStart=/usr/sbin/muxtra-slot startup-disk muxtra
ExecStartPost=/usr/sbin/muxtra-slot esp-write /bin/rm -f /boot/efi/muxtra/make-startup-disk

[Install]
WantedBy=multi-user.target
EOF
in_target systemctl enable muxtra-startup-disk.service >/dev/null
# After `muxtra poof --whole-drive`: once Muxtra is the startup disk, erase
# what macOS had (the list the install wrote), restart once, and let the
# initramfs move home into that space (muxtra-grow-home).
cat > "$TARGET/usr/lib/muxtra/take-whole-drive" <<'EOF'
#!/bin/bash
# Gives Muxtra the whole drive after a whole-drive install. Two steps, one
# per start:
#  1. take-whole-drive exists: check everything, erase the partitions it
#     lists, ask the next start to move home (muxtra.grow-home), restart.
#  2. whole-drive-home exists: home has moved; tidy up.
# Anything unexpected stops it before anything is erased; macOS is left as
# it was and the reason is printed (journalctl -u muxtra-whole-drive).
set -euo pipefail
ESP=/boot/efi
FLAG=$ESP/muxtra/take-whole-drive
MOVED=$ESP/muxtra/whole-drive-home
ROOT_TYPE=4f68bce3-e8cd-4db1-96e7-fbcaf984b709
HOME_TYPE=933ac7e1-2eb4-4f13-b844-0e14e2aef915
say() { echo "muxtra: $*"; }
stop() { say "$* macOS's part of the drive was not erased."; exit 0; }
lower() { tr '[:upper:]' '[:lower:]' <<<"$1"; }
# The drive a partition is on, like nvme0n1.
disk_of() { local d; d="$(readlink -f "/sys/class/block/${1##*/}/..")"; echo "${d##*/}"; }
entries() { ls "$ESP"/loader/entries/muxtra-*.conf 2>/dev/null; }

if [ ! -e "$FLAG" ]; then
  [ -e "$MOVED" ] || exit 0
  home="$(readlink -f /dev/muxtra/muxtra-home)"; efi="$(readlink -f /dev/muxtra/muxtra-efi)"
  if [ "$(cat "/sys/class/block/${home##*/}/start")" -lt "$(cat "/sys/class/block/${efi##*/}/start")" ]; then
    for e in $(entries); do sed -i 's/ muxtra\.grow-home//' "$e"; done
    rm -f "$MOVED"
    # The boot entries changed on purpose: take them as they are now.
    muxtra-slot record
    sync -f "$ESP"
    say "Muxtra has this Mac's whole drive. Home is $(df -h --output=size /home | tail -n 1 | tr -d ' ')."
  else
    say "Home has not moved yet; it stays where it is and works as before."
  fi
  exit 0
fi

# Step 1. Only from the very drive the list was written for, and only once
# a ready-made image has been set up (otherwise nobody could get in).
/usr/lib/muxtra/setup ready >/dev/null 2>&1 || stop "The first start has not set Muxtra up yet."
[ -r /run/muxtra/boot-disk ] || stop "Muxtra does not know which drive it started from."
. /run/muxtra/boot-disk
[ -n "${DISK:-}" ] || stop "Muxtra does not know which drive it started from."
for m in / "$ESP" /home; do
  [ "$(disk_of "$(readlink -f "$(findmnt -no SOURCE "$m")")")" = "$DISK" ] \
    || stop "$m is not on the drive Muxtra started from."
done
status="$(muxtra-slot startup-disk status 2>&1 || true)"
grep -q "starts Muxtra" <<<"$status" || stop "Muxtra is not the startup disk yet, so erasing macOS could leave the Mac unable to start."

keep=() erase=()
while read -r kind uuid _; do
  case "$kind" in
    keep) keep+=("$(lower "$uuid")") ;;
    erase) erase+=("$(lower "$uuid")") ;;
  esac
done <"$FLAG"
[ ${#keep[@]} -eq 4 ] || stop "The install's list of Muxtra's partitions is incomplete."
for uuid in "${keep[@]}"; do
  dev="$(readlink -f "/dev/disk/by-partuuid/$uuid" 2>/dev/null)" || dev=""
  [ -b "$dev" ] && [ "$(disk_of "$dev")" = "$DISK" ] || stop "One of Muxtra's own partitions ($uuid) is not on this drive."
done
nums=()
for uuid in "${erase[@]}"; do
  dev="$(readlink -f "/dev/disk/by-partuuid/$uuid" 2>/dev/null)" || dev=""
  [ -b "$dev" ] || continue  # already gone (a start that stopped halfway)
  [ "$(disk_of "$dev")" = "$DISK" ] || stop "A partition on the list ($uuid) is on another drive."
  type="$(lower "$(lsblk -dno PARTTYPE "$dev")")"
  [ "$type" != "$ROOT_TYPE" ] && [ "$type" != "$HOME_TYPE" ] || stop "A partition on the list looks like Muxtra's own."
  findmnt -S "$dev" >/dev/null && stop "A partition on the list ($dev) is in use."
  nums+=("$(cat "/sys/class/block/${dev##*/}/partition")")
done
# Nothing new may have appeared on the drive since the install.
for p in /sys/class/block/"$DISK"/"$DISK"*; do
  [ -r "$p/partition" ] || continue
  uuid="$(lower "$(lsblk -dno PARTUUID "/dev/${p##*/}")")"
  case " ${keep[*]} ${erase[*]} " in
    *" $uuid "*) ;;
    *) stop "The drive has a partition the install did not know about (/dev/${p##*/})." ;;
  esac
done

if [ ${#nums[@]} -gt 0 ]; then
  say "Erasing macOS and the rest of this drive, as the whole-drive install asked."
  # The kernel keeps the old table while partitions are in use; the restart
  # below picks up the new one.
  sfdisk --quiet --no-reread --delete "/dev/$DISK" "${nums[@]}" >/dev/null 2>&1 || true
  left="$(sfdisk --quiet --dump "/dev/$DISK" 2>/dev/null)"
  for uuid in "${erase[@]}"; do
    grep -qi "uuid=$uuid" <<<"$left" && { say "Could not erase partition $uuid."; exit 1; }
  done
fi
# There is no other system to go back to any more.
rm -rf "$ESP/muxtra/startup-before"
for e in $(entries); do
  grep -q 'muxtra\.grow-home' "$e" || sed -i 's/^\(options .*\)$/\1 muxtra.grow-home/' "$e"
done
: >"$MOVED"
rm -f "$FLAG"
muxtra-slot record
sync -f "$ESP"
say "macOS is erased. Restarting once to give its space to Muxtra."
systemctl --no-block reboot
EOF
chmod 0755 "$TARGET/usr/lib/muxtra/take-whole-drive"
cat > "$TARGET/etc/systemd/system/muxtra-whole-drive.service" <<'EOF'
[Unit]
Description=Give Muxtra this Mac's whole drive, after a whole-drive install
ConditionPathExists=|/boot/efi/muxtra/take-whole-drive
ConditionPathExists=|/boot/efi/muxtra/whole-drive-home
After=local-fs.target muxtra-startup-disk.service

[Service]
Type=oneshot
# Never erase macOS for a ready-made image that is not set up.
ExecCondition=/usr/lib/muxtra/setup ready
ExecStart=/usr/sbin/muxtra-slot esp-write /usr/lib/muxtra/take-whole-drive
StandardOutput=journal+console

[Install]
WantedBy=multi-user.target
EOF
in_target systemctl enable muxtra-whole-drive.service >/dev/null
# Without its init program, Debian's initramfs starts a bare shell and
# waits there forever. Panic instead, so the Mac restarts (panic=10).
install -d "$TARGET/etc/initramfs-tools/scripts/init-bottom"
cat > "$TARGET/etc/initramfs-tools/scripts/init-bottom/muxtra-init" <<'EOF'
#!/bin/sh
case "$1" in prereqs) exit 0 ;; esac
. /scripts/functions
# /sbin/init is a link to an absolute path, so test the link itself.
[ -L "${rootmnt:?}/sbin/init" ] || [ -e "${rootmnt}/sbin/init" ] && exit 0
panic "This system slot has no /sbin/init, so it cannot start."
EOF
chmod 0755 "$TARGET/etc/initramfs-tools/scripts/init-bottom/muxtra-init"

# Text console on screen only. No serial console: on a real Mac, ttyS0 is
# the UART wired to the Bluetooth chip, and a console there floods the log
# with "sysrq" lines and takes the UART away from Bluetooth. Virtual Macs
# (`muxtra check`, scripts/test-*.sh) add console=ttyS0 through QEMU's
# SMBIOS, which systemd-boot appends to the command line.
# panic=10: a kernel that cannot start restarts after 10 seconds instead of
# stopping, so a broken update uses up its tries.
cmdline="root=PARTLABEL=muxtra-root-a rw quiet panic=10 console=tty0"
if [ "$WITH_WIFI" = 1 ] && [ -n "$WIFI_COUNTRY" ]; then
  # Wi-Fi rules for this country. Some Broadcom chips (2016 MacBook Pro)
  # fail to connect under the default worldwide rules.
  cmdline="$cmdline cfg80211.ieee80211_regdom=$WIFI_COUNTRY"
fi
if [ -n "$KERNEL_ARGS" ]; then
  cmdline="$cmdline $KERNEL_ARGS"
fi
echo "$cmdline" > "$TARGET/etc/kernel/cmdline"
if [ ${#EARLY_MODULES[@]} -gt 0 ]; then
  # Load these drivers before the login prompt (the built-in keyboard).
  printf '%s\n' "${EARLY_MODULES[@]}" >> "$TARGET/etc/initramfs-tools/modules"
fi
in_target update-initramfs -u -k all >/dev/null
# Hide the builder's own firmware so nothing tries to change its boot
# settings: swap in an empty /sys while systemd-boot installs. The Mac
# finds systemd-boot at the standard EFI/BOOT/BOOTX64.EFI path anyway.
umount "$TARGET/sys"
mount -t tmpfs nosys "$TARGET/sys"
apt_target install -y -qq systemd-boot >/dev/null
in_target bootctl install --no-variables --esp-path=/boot/efi >/dev/null
umount "$TARGET/sys"
mount -t sysfs sys "$TARGET/sys"
in_target muxtra-slot refresh >/dev/null
[ -s "$TARGET/boot/efi/muxtra-a/linux" ] && [ -s "$TARGET/boot/efi/loader/entries/muxtra-a.conf" ] \
  || { echo "The kernel did not reach the EFI partition." >&2; exit 1; }

# Locks (boot.locked). Everything below is in place on every system, and
# does nothing while /etc/muxtra/locked is empty. See muxtra-slot.
install -d "$TARGET/etc/muxtra"
printf '%s\n' "${LOCKED[@]}" | grep . > "$TARGET/etc/muxtra/locked" || true
# Unlocks, and updates of a locked kernel, are approved with a signature
# from one of these keys, made on the person's own Mac.
for key in "${SSH_KEYS[@]}"; do
  printf 'muxtra namespaces="muxtra" %s\n' "$key"
done > "$TARGET/etc/muxtra/approvers"
chmod 0644 "$TARGET/etc/muxtra/locked" "$TARGET/etc/muxtra/approvers"
cat > "$TARGET/etc/apt/apt.conf.d/50muxtra-locks" <<'EOF'
// Muxtra: apt refuses to change a locked kernel or to remove the bootloader.
DPkg::Pre-Install-Pkgs { "/usr/sbin/muxtra-slot apt-guard"; };
DPkg::Tools::Options::/usr/sbin/muxtra-slot::Version "2";
EOF
# bootctl as people and scripts type it (systemd-boot's own package
# scripts too) goes through this: refused while the bootloader is locked,
# and given the boot partition to write to while it is not.
install -d "$TARGET/usr/local/sbin"
cat > "$TARGET/usr/local/sbin/bootctl" <<'EOF'
#!/bin/bash
# Muxtra: keeps a locked bootloader from being changed (see muxtra-slot).
verb=""
for a in "$@"; do case "$a" in -*) ;; *) verb="$a"; break ;; esac; done
[ "$(id -u)" = 0 ] || exec /usr/bin/bootctl "$@"
locked=0
if grep -qx bootloader /etc/muxtra/locked 2>/dev/null; then
  until="$(cat /run/muxtra/unlocked/bootloader 2>/dev/null)" || until=0
  { [[ "$until" =~ ^[0-9]+$ ]] && [ "$(date +%s)" -lt "$until" ]; } || locked=1
fi
case "$verb" in
  install|update|remove|unlink|cleanup|set-*|reboot-to-firmware)
    if [ "$locked" = 1 ]; then
      echo "The bootloader is locked in muxtra.toml, so \`bootctl $verb\` did not run. To change it on purpose, run \`muxtra unlock bootloader\` on your own Mac first." >&2
      # systemd-boot's package runs `bootctl update` on upgrades. That is
      # not an error: the bootloader just stays as it is.
      [ "$verb" = update ] && exit 0
      exit 1
    fi
    exec /usr/sbin/muxtra-slot esp-write /usr/bin/bootctl "$@" ;;
  random-seed) exec /usr/sbin/muxtra-slot esp-write /usr/bin/bootctl "$@" ;;
esac
exec /usr/bin/bootctl "$@"
EOF
chmod 0755 "$TARGET/usr/local/sbin/bootctl"
# systemd's own writers to the boot partition go through the same window.
install -d "$TARGET/etc/systemd/system/systemd-bless-boot.service.d" \
  "$TARGET/etc/systemd/system/systemd-boot-random-seed.service.d" \
  "$TARGET/etc/systemd/system/systemd-boot-update.service.d"
printf '[Service]\nExecStart=\nExecStart=/usr/sbin/muxtra-slot esp-write /usr/lib/systemd/systemd-bless-boot good\n' \
  > "$TARGET/etc/systemd/system/systemd-bless-boot.service.d/muxtra-locks.conf"
printf '[Service]\nExecStart=\nExecStart=/usr/sbin/muxtra-slot esp-write /usr/bin/bootctl --graceful random-seed\n' \
  > "$TARGET/etc/systemd/system/systemd-boot-random-seed.service.d/muxtra-locks.conf"
printf '[Service]\nExecStart=\nExecStart=/usr/local/sbin/bootctl --no-variables --graceful update\n' \
  > "$TARGET/etc/systemd/system/systemd-boot-update.service.d/muxtra-locks.conf"
cat > "$TARGET/etc/systemd/system/muxtra-locks.service" <<'EOF'
[Unit]
Description=Keep the locked kernel and bootloader locked
After=local-fs.target muxtra-startup-disk.service muxtra-whole-drive.service

[Service]
Type=oneshot
ExecStart=/usr/sbin/muxtra-slot boot-locks

[Install]
WantedBy=multi-user.target
EOF
in_target systemctl enable muxtra-locks.service >/dev/null

# The first start of a ready-made image (see muxtra-setup). Every image
# has the script, so `muxtra check` can ask it; only ready-made images
# (/etc/muxtra/family) have anything for it to do.
install -m 0755 "$here/muxtra-setup" "$TARGET/usr/lib/muxtra/setup"
cat > "$TARGET/etc/systemd/system/muxtra-setup.service" <<'EOF'
[Unit]
Description=Set up this ready-made Muxtra image from its settings
ConditionPathExists=/etc/muxtra/family
ConditionPathExists=!/var/lib/muxtra/setup/early-done
After=local-fs.target
Before=ssh.service getty@tty1.service systemd-user-sessions.service iwd.service avahi-daemon.service
Before=tailscaled.service bluetooth.service muxtra-locks.service muxtra-health.service
Before=muxtra-startup-disk.service muxtra-whole-drive.service

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/usr/sbin/muxtra-slot esp-write /usr/lib/muxtra/setup early
StandardOutput=journal+console

[Install]
WantedBy=multi-user.target
EOF
cat > "$TARGET/etc/systemd/system/muxtra-setup-late.service" <<'EOF'
[Unit]
Description=Finish setting up this ready-made Muxtra image (drivers, agents)
ConditionPathExists=/etc/muxtra/family
ConditionPathExists=/var/lib/muxtra/setup/early-done
ConditionPathExists=!/var/lib/muxtra/setup/done
After=muxtra-setup.service network-online.target
Wants=network-online.target

[Service]
Type=oneshot
Nice=10
ExecStart=/usr/lib/muxtra/setup late
EOF
cat > "$TARGET/etc/systemd/system/muxtra-setup-late.timer" <<'EOF'
[Unit]
Description=Finish setting up this ready-made Muxtra image, until it is done

[Timer]
OnBootSec=20s
OnUnitInactiveSec=3min

[Install]
WantedBy=timers.target
EOF
if [ -n "$FAMILY" ]; then
  printf '%s %s\n' "$FAMILY" "$IMAGE_VERSION" > "$TARGET/etc/muxtra/family"
  in_target systemctl enable muxtra-setup.service muxtra-setup-late.timer >/dev/null
  # Bluetooth is in the image but off, unless the settings turn it on.
  in_target systemctl disable bluetooth.service >/dev/null 2>&1 || true
fi

# The screen turns off after a while with no typing, and a key press turns
# it back on (hardware.screen_off_minutes in muxtra.toml: 10 unless set, 0
# keeps it on). A Mac that agents work on does not need its screen lit, and
# a console that shows the same picture for hours wears the panel: on a
# MacBookPro13,3 one left on for ten hours began to show doubled, jittering
# text. Set from the running system, not on the kernel command line, so it
# is the same for custom builds, ready-made images and updates, and is not
# behind the kernel lock. Only ever a timeout: `setterm --blank force`
# would make the screen ignore key presses.
printf '%s\n' "$SCREEN_OFF_MINUTES" > "$TARGET/etc/muxtra/screen-off-minutes"
chmod 0644 "$TARGET/etc/muxtra/screen-off-minutes"
cat > "$TARGET/usr/lib/muxtra/screen-off" <<'EOF'
#!/bin/sh
# Sets how long the Mac's screen stays on with no typing. The minutes come
# from /etc/muxtra/screen-off-minutes: 0 keeps the screen on, and a file
# that is missing or does not hold 0 to 60 means the usual 10.
# Never fails: a screen that stays on must not make a start look broken.
minutes="$(cat /etc/muxtra/screen-off-minutes 2>/dev/null)" || minutes=""
case "$minutes" in
  [0-9]|[1-5][0-9]|60) ;;
  *) minutes=10 ;;
esac
# No screen console (some virtual machines): nothing to set.
[ -c /dev/tty1 ] || exit 0
if ! TERM=linux setterm --blank "$minutes" >/dev/tty1; then
  echo "Could not set when the screen turns off, so it stays as it was." >&2
fi
exit 0
EOF
chmod 0755 "$TARGET/usr/lib/muxtra/screen-off"
cat > "$TARGET/etc/systemd/system/muxtra-screen-off.service" <<'EOF'
[Unit]
Description=Turn the screen off after a while with no typing
After=muxtra-setup.service systemd-vconsole-setup.service

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/usr/lib/muxtra/screen-off

[Install]
WantedBy=multi-user.target
EOF
in_target systemctl enable muxtra-screen-off.service >/dev/null

# Closing the lid does nothing (hardware.sleep_on_lid_close in muxtra.toml
# turns sleep on). logind's own default puts a MacBook to sleep when its
# lid closes, and a sleeping Mac stops everything on it, agents and SSH
# included, until the lid opens again. Only the lid: the power button and
# `systemctl suspend` still work. A logind drop-in, in place before logind
# first starts, so it is the same for custom builds and updates; a ready-
# made image's first start rewrites it from its settings.
install -d "$TARGET/etc/systemd/logind.conf.d"
if [ "$SLEEP_ON_LID_CLOSE" = 1 ]; then
  lid=suspend lid_words="puts the Mac to sleep"
else
  lid=ignore lid_words="does nothing"
fi
cat > "$TARGET/etc/systemd/logind.conf.d/muxtra-lid.conf" <<EOF
# Muxtra: closing the lid $lid_words (hardware.sleep_on_lid_close in muxtra.toml).
[Login]
HandleLidSwitch=$lid
HandleLidSwitchExternalPower=$lid
HandleLidSwitchDocked=ignore
EOF
chmod 0644 "$TARGET/etc/systemd/logind.conf.d/muxtra-lid.conf"

# A note for the coding agents on the Mac, in the user's home: what this
# system is, and what not to fight with.
install -d "$TARGET/usr/share/muxtra"
cat > "$TARGET/usr/share/muxtra/AGENTS.md" <<'EOF'
# This Mac runs Muxtra

Muxtra is Debian 13 with a thin layer for Intel Macs. Everything that
works on Debian works here: use apt, systemd and the usual tools.

## Things that work differently

- **Two system slots.** The system lives in slot A or slot B. Updates come
  from the person's own Mac (`muxtra update`) and go into the other slot;
  if one does not start three times, the Mac goes back on its own.
  `muxtra-slot status` shows the slots. Files in /home are kept across
  updates. Changes elsewhere (apt installs, /etc edits) stay in the slot
  you are on and are replaced by the next update.
- **Locks.** `cat /etc/muxtra/locked` lists what is locked. While
  something is locked, the tools refuse to change it, even as root, and
  the lock list itself cannot be changed. Do not try to get around a lock.
  If a task needs a locked part changed, stop and ask the person: they run
  `muxtra unlock <part>` on their own Mac. `sudo muxtra-slot locks` shows
  what is locked and whether it held.
  - `kernel` and `bootloader`: the boot partition (/boot/efi) is
    read-only, apt will not change the kernel, and bootctl refuses changes.
  - `ssh`: the SSH server reads only /etc/muxtra/ssh/sshd_config, and the
    keys from the person's muxtra.toml are in
    /etc/muxtra/ssh/authorized_keys/. Edits to /etc/ssh/sshd_config and
    /etc/ssh/sshd_config.d/ are ignored while SSH is locked; keys added to
    ~/.ssh/authorized_keys still work.
- **Wi-Fi** is iwd (`iwctl`), with addresses from systemd-networkd.
- **The screen turns off** after a while with no typing (10 minutes unless
  the person's muxtra.toml says otherwise), and a key press turns it back
  on. The Mac keeps running. /etc/muxtra/screen-off-minutes holds the
  minutes (0 keeps the screen on), and
  `sudo systemctl restart muxtra-screen-off` applies a change, until the
  next update. Never run `setterm --blank force`: the screen then ignores
  key presses.
- **Closing the lid does nothing** (unless the person's muxtra.toml asks
  for sleep): the Mac keeps running with its lid shut. The setting is in
  /etc/systemd/logind.conf.d/muxtra-lid.conf. Do not put the Mac to sleep
  (`systemctl suspend`): nothing on it runs until someone wakes it.
- **First start.** On a ready-made image, `sudo /usr/lib/muxtra/setup status`
  says whether the first start finished (drivers, coding agents).
EOF
chmod 0644 "$TARGET/usr/share/muxtra/AGENTS.md"
if [ -n "$USER_NAME" ]; then
  install -m 0644 "$TARGET/usr/share/muxtra/AGENTS.md" "$TARGET/home/$USER_NAME/AGENTS.md"
  in_target chown "$USER_NAME:$USER_NAME" "/home/$USER_NAME/AGENTS.md"
fi
# An update keeps the home folder, so the note also goes in at every start
# when it is missing (written as the user; an existing one is left as is).
cat > "$TARGET/usr/lib/muxtra/agents-note" <<'EOF'
#!/bin/sh
u="$(cat /etc/muxtra/user 2>/dev/null)" || exit 0
[ -n "$u" ] && [ -d "/home/$u" ] && id "$u" >/dev/null 2>&1 || exit 0
exec runuser -u "$u" -- env HOME="/home/$u" sh -c \
  '[ -e "$HOME/AGENTS.md" ] || [ -L "$HOME/AGENTS.md" ] || cat >"$HOME/AGENTS.md"' </usr/share/muxtra/AGENTS.md
EOF
chmod 0755 "$TARGET/usr/lib/muxtra/agents-note"
cat > "$TARGET/etc/systemd/system/muxtra-agents-note.service" <<'EOF'
[Unit]
Description=Put the note for agents in the home folder, if it is missing
After=local-fs.target muxtra-setup.service

[Service]
Type=oneshot
ExecStart=/usr/lib/muxtra/agents-note

[Install]
WantedBy=multi-user.target
EOF
in_target systemctl enable muxtra-agents-note.service >/dev/null
if printf '%s\n' "${LOCKED[@]}" | grep -qx kernel; then
  # `apt upgrade` leaves the kernel as built; updates bring new ones.
  mapfile -t kernels < <(in_target dpkg-query -W -f '${Package} ${Status}\n' 'linux-image-*' | awk '$4 == "installed" {print $1}')
  in_target apt-mark hold "${kernels[@]}" >/dev/null
fi

# ---------------------------------------------------------------------------
step 7 "Cleaning up"
apt_target clean
# Now that downloads are done, hand DNS to systemd-resolved on the Mac.
ln -sf /run/systemd/resolve/stub-resolv.conf "$TARGET/etc/resolv.conf"
: > "$TARGET/etc/machine-id"
rm -f "$TARGET/var/lib/dbus/machine-id"
sync
echo "MUXTRA-SIZE $(du -sxm "$TARGET" | cut -f1)"
