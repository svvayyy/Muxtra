#!/bin/bash
# Muxtra next to macOS. Runs as root on a Mac running macOS: sent over SSH
# by `muxtra poof --host <mac> --next-to-macos`, or run by
# `muxtra poof --next-to-macos` on the Mac itself. Uses only what every Mac
# has: bash, diskutil, plutil, newfs_msdos, hdiutil and Perl.
#
#   next-to-macos.sh MODEL BYTES ROOT_BYTES HOME_BYTES [next|whole] [KERNEL_ARGS]
#
# MODEL is the Mac model the image was built for; BYTES is how much of the
# drive Muxtra gets; ROOT_BYTES and HOME_BYTES are the sizes of the image's
# system slot and home, which the new partitions must hold. It shrinks macOS's APFS container by BYTES, adds
# Muxtra's partitions in the space (macOS cannot name them, so the boot
# entry asks Muxtra to name them on first boot), then reads the system
# from stdin (see the stream format below) and sets up the boot partition.
#
# With "whole" (muxtra poof --whole-drive), it also writes the list of every
# other partition on the drive to muxtra/take-whole-drive on Muxtra's boot
# partition. Muxtra's first start erases exactly those (macOS, its EFI
# partition, anything else) once it is the startup disk. macOS cannot erase
# the drive it runs from, so that part happens on Muxtra.
#
# KERNEL_ARGS are this model's kernel options, for a ready-made image (one
# image for a whole family of Macs); they go into the boot entry. A
# ready-made image also gets its settings (inside the boot files that are
# sent), and on T2 Macs Apple's Wi-Fi firmware from this Mac's macOS (sent
# as the part "firmware"): its first start applies both, then wipes them.
#
# Lines starting with MUXTRA-STEP are progress for the CLI.

set -euo pipefail
export PATH=/usr/bin:/bin:/usr/sbin:/sbin

MODEL="$1"
BYTES="$2"
ROOT_BYTES="$3"
HOME_BYTES="$4"
MODE="${5:-next}"
KERNEL_ARGS="${6:-}"
ESP_TYPE=C12A7328-F81F-11D2-BA4B-00A0C93EC93B
ROOT_TYPE=4F68BCE3-E8CD-4DB1-96E7-FBCAF984B709
HOME_TYPE=933AC7E1-2EB4-4F13-B844-0E14E2AEF915
# What diskutil makes for each size (it takes room for its own Apple_Boot
# helper partitions out of these, which are removed afterwards).
ESP_SIZE=1000000000
SLOT_SIZE=5000000000
SPARE=500000000
TOTAL_STEPS=5
work=""

step() { echo "MUXTRA-STEP $1/$TOTAL_STEPS $2"; }
# The CLI shows the MUXTRA-ERROR line, not whatever else went to stderr.
die() { echo "MUXTRA-ERROR $*"; echo "$*" >&2; exit 1; }
cleanup() {
  [ -n "$work" ] || return 0
  for m in "$work/src" "$work/esp"; do
    umount "$m" >/dev/null 2>&1 || diskutil unmount force "$m" >/dev/null 2>&1 || true
  done
  [ -n "${image_dev:-}" ] && hdiutil detach -quiet -force "$image_dev" >/dev/null 2>&1 || true
  rm -rf "$work" >/dev/null 2>&1 || true
}
trap cleanup EXIT

# plist value of KEY from `diskutil ... -plist` output on stdin.
pval() { plutil -extract "$1" raw -o - - 2>/dev/null; }

# Partitions of a disk, one per line: id type uuid size.
partitions() {
  local plist i id
  plist="$(diskutil list -plist "$1")"
  for ((i = 0; ; i++)); do
    id="$(pval "AllDisksAndPartitions.0.Partitions.$i.DeviceIdentifier" <<<"$plist")" || break
    echo "$id $(pval "AllDisksAndPartitions.0.Partitions.$i.Content" <<<"$plist") $(pval "AllDisksAndPartitions.0.Partitions.$i.DiskUUID" <<<"$plist") $(pval "AllDisksAndPartitions.0.Partitions.$i.Size" <<<"$plist")"
  done
}

# Adds a partition after $1 and prints the new one's id. Also notes any
# Apple_Boot helper partition diskutil sneaks in, to remove later.
add_partition() {
  local after="$1" type="$2" size="$3" before after_list id
  before="$(partitions "$disk" | cut -d' ' -f1)"
  diskutil addPartition "$after" "%$type%" %noformat% "${size}b" >/dev/null \
    || die "macOS would not add a partition for Muxtra."
  after_list="$(partitions "$disk")"
  while read -r id ptype _ _; do
    grep -qx "$id" <<<"$before" && continue
    if [ "$ptype" = Apple_Boot ]; then
      echo "$id" >>"$work/booters"
    else
      echo "$id"
    fi
  done <<<"$after_list"
}

# ---------------------------------------------------------------------------
step 1 "Checking this Mac"
[ "$(uname)" = Darwin ] || die "This is not a Mac running macOS."
[[ "$KERNEL_ARGS" =~ ^[A-Za-z0-9_.,=:+\ -]*$ ]] || die "The kernel options for this Mac are not plain options."
# plutil's raw output (pval) first appeared in macOS 12.
version="$(sw_vers -productVersion)"
major="${version%%.*}"
if ! [ "$major" -eq "$major" ] 2>/dev/null || [ "$major" -lt 12 ]; then
  die "This Mac runs macOS $version. Putting Muxtra next to macOS needs macOS 12 (Monterey) or newer. Update macOS in System Settings if this Mac can, or put Muxtra on a USB drive with \`muxtra poof\` instead."
fi
if fdesetup status 2>/dev/null | grep -q "in progress"; then
  die "FileVault is still encrypting or decrypting this Mac's drive. macOS cannot make room while that runs. Wait until it finishes (System Settings, Privacy & Security, FileVault), then run again."
fi
actual="$(sysctl -n hw.model)"
[ "$actual" = "$MODEL" ] \
  || die "This Mac is a $actual, but muxtra.toml is for a $MODEL. Change mac = \"$actual\" in muxtra.toml and run again."
store="$(diskutil info -plist / | plutil -extract APFSPhysicalStores.0.APFSPhysicalStore raw -o - -)" \
  || die "macOS is not on an APFS drive, so Muxtra cannot make room next to it."
disk="$(diskutil info -plist "$store" | pval ParentWholeDisk)"
if partitions "$disk" | awk '{print $2}' | grep -qx "$ROOT_TYPE"; then
  die "Muxtra is already on this Mac's drive. Use \`muxtra update\` to put a new build on it."
fi
limits="$(diskutil apfs resizeContainer "$store" limits -plist)"
current="$(pval CurrentSize <<<"$limits")"
floor="$(pval MinimumSizePreferred <<<"$limits")"
new=$((current - BYTES))
# The same words as the CLI's own check (next_to_macos::review).
spare=$(((current - floor) / 1000000000))
needs="macOS needs $(((floor + 999999999) / 1000000000)) GB of its $(((current + 500000000) / 1000000000)) GB"
if [ "$spare" -lt 16 ]; then
  die "This Mac's drive is too full. $needs, which leaves $spare GB, and Muxtra needs at least 16 GB. Free up at least $((16 - spare)) GB in macOS (System Settings, General, Storage), then run again. Deleted files can stay in local Time Machine snapshots for a day; \`tmutil listlocalsnapshots /\` lists them."
fi
if [ "$new" -lt "$floor" ]; then
  die "This Mac can give Muxtra at most $spare GB: $needs. Run again with --size ${spare}g, or free up space in macOS (System Settings, General, Storage)."
fi
home_size=$((BYTES - ESP_SIZE - 2 * SLOT_SIZE - SPARE))
[ "$home_size" -ge $((HOME_BYTES + 1000000000)) ] || die "That is not enough room for Muxtra. Give it at least 16 GB."
# diskutil keeps up to 128 MiB of each size for a helper partition.
[ $((SLOT_SIZE - 134217728)) -ge "$ROOT_BYTES" ] || die "This build's system slot is bigger than Muxtra makes room for."
block="$(diskutil info -plist "$disk" | pval DeviceBlockSize)"
work="$(mktemp -d /tmp/muxtra.XXXXXX)"
: >"$work/booters"

# ---------------------------------------------------------------------------
step 2 "Making room: macOS keeps $((new / 1000000000)) GB, Muxtra gets $((BYTES / 1000000000)) GB"
# A resize stopped halfway can leave the drive in a state diskutil refuses
# to touch again, so a dropped connection must not stop it.
trap '' HUP
out="$(diskutil apfs resizeContainer "$store" "${new}b" 2>&1)" \
  || die "macOS could not shrink its part of the drive, so nothing changed. Often local Time Machine snapshots hold the space: \`tmutil listlocalsnapshots /\` lists them, and they go away on their own within a day. What macOS said: $(tail -n 1 <<<"$out")"
esp="$(add_partition "$store" "$ESP_TYPE" "$ESP_SIZE")"
root_a="$(add_partition "$esp" "$ROOT_TYPE" "$SLOT_SIZE")"
root_b="$(add_partition "$root_a" "$ROOT_TYPE" "$SLOT_SIZE")"
home="$(add_partition "$root_b" "$HOME_TYPE" "$home_size")"
while read -r booter; do
  [ -n "$booter" ] && diskutil eraseVolume "Free Space" %noformat% "$booter" >/dev/null
done <"$work/booters"
uuid_of() { partitions "$disk" | awk -v id="$1" '$1 == id {print $3}'; }
names="$(uuid_of "$esp"):muxtra-efi:$ESP_TYPE,$(uuid_of "$root_a"):muxtra-root-a:$ROOT_TYPE,$(uuid_of "$root_b"):muxtra-root-b:$ROOT_TYPE,$(uuid_of "$home"):muxtra-home:$HOME_TYPE"
names="$(tr 'A-Z' 'a-z' <<<"$names")"
if [ "$MODE" = whole ]; then
  # Everything on the drive that is not Muxtra's, by unique partition GUID.
  : >"$work/take"
  for id in "$esp" "$root_a" "$root_b" "$home"; do
    echo "keep $(uuid_of "$id")" >>"$work/take"
  done
  plist="$(diskutil list -plist "$disk")"
  for ((i = 0; ; i++)); do
    id="$(pval "AllDisksAndPartitions.0.Partitions.$i.DeviceIdentifier" <<<"$plist")" || break
    case " $esp $root_a $root_b $home " in *" $id "*) continue ;; esac
    uuid="$(pval "AllDisksAndPartitions.0.Partitions.$i.DiskUUID" <<<"$plist")" \
      || die "Could not read the ID of $id, so Muxtra will not plan to erase it."
    echo "erase $uuid $id" >>"$work/take"
  done
  grep -q '^erase ' "$work/take" || die "Found nothing of macOS's to erase on this drive."
fi
# A slot with nothing in it, so nothing old looks like a system.
dd if=/dev/zero of="/dev/r$root_b" bs=1048576 count=16 2>/dev/null

# ---------------------------------------------------------------------------
# The stream: for each part, "S <name> <bytes>", then "D <offset> <length>"
# followed by that many bytes, then "E <sha256 of all D data>". "Q" ends it.
# Parts: root, home (raw partitions) and esp (a FAT image, read as a file).
step 3 "Receiving Muxtra"
MUXTRA_ROOT="/dev/r$root_a" MUXTRA_HOME="/dev/r$home" MUXTRA_ESP="$work/esp.img" MUXTRA_FIRMWARE="$work/firmware.tar" \
  MUXTRA_BLOCK="$block" /usr/bin/perl -e '
use strict; use warnings; use Fcntl; use Digest::SHA;
binmode STDIN;
my %target = (root => $ENV{MUXTRA_ROOT}, home => $ENV{MUXTRA_HOME}, esp => $ENV{MUXTRA_ESP}, firmware => $ENV{MUXTRA_FIRMWARE});
my $block = $ENV{MUXTRA_BLOCK} || 512;
sub line { my $l = ""; my $c; while (sysread(STDIN, $c, 1)) { last if $c eq "\n"; $l .= $c } return $l }
sub readn { my ($n) = @_; my $buf = ""; while (length($buf) < $n) { my $got = sysread(STDIN, $buf, $n - length($buf), length($buf)); die "The connection ended in the middle of the system.\n" unless $got } return $buf }
while (1) {
  my $l = line();
  last if $l eq "Q";
  my (undef, $name, $size) = split / /, $l;
  my $path = $target{$name} or die "Unknown part $name\n";
  my $raw = $path =~ m{^/dev/};
  sysopen(my $fh, $path, $raw ? O_RDWR : (O_RDWR | O_CREAT | O_TRUNC)) or die "Cannot open $path: $!\n";
  truncate($fh, $size) unless $raw;
  my $sha = Digest::SHA->new(256); my @ranges; my $sent;
  while (1) {
    my ($tag, $a, $b) = split / /, line();
    if ($tag eq "E") {
      # hexdigest also resets the digest, so read it once.
      $sent = $sha->hexdigest;
      die "$name did not arrive intact.\n" unless $a eq $sent;
      last;
    }
    my ($off, $len) = ($a, $b);
    die "Bad range in $name\n" if $off + $len > $size || ($raw && ($off % $block || $len % $block));
    my $left = $len; my $pos = $off;
    while ($left) {
      my $n = $left > 8388608 ? 8388608 : $left;
      my $data = readn($n); $sha->add($data);
      sysseek($fh, $pos, 0) or die "seek: $!\n";
      syswrite($fh, $data) == $n or die "Writing $name failed: $!\n";
      $pos += $n; $left -= $n;
    }
    push @ranges, [$off, $len];
  }
  # Read everything back and check it against what was sent.
  my $check = Digest::SHA->new(256);
  for my $r (@ranges) {
    my ($pos, $left) = @$r;
    while ($left) {
      my $n = $left > 8388608 ? 8388608 : $left; my $data;
      sysseek($fh, $pos, 0); sysread($fh, $data, $n) == $n or die "Reading $name back failed: $!\n";
      $check->add($data); $pos += $n; $left -= $n;
    }
  }
  die "$name was not written correctly to the drive.\n" unless $check->hexdigest eq $sent;
  close $fh;
  print "MUXTRA-PART $name ok\n";
}
' || die "Muxtra did not arrive intact, so it will not start. macOS still starts as before. Its partitions are still on the drive: remove them in Disk Utility, then run again."

# ---------------------------------------------------------------------------
step 4 "Setting up the boot partition"
newfs_msdos -F 32 -v MUXTRA "/dev/r$esp" >/dev/null 2>&1 || die "Could not format Muxtra's boot partition."
mkdir -p "$work/esp" "$work/src"
# macOS may have opened the new partition on its own.
diskutil unmount "/dev/$esp" >/dev/null 2>&1 || true
out="$(mount -t msdos "/dev/$esp" "$work/esp" 2>&1)" || die "Could not open Muxtra's boot partition: $out"
# Keep Spotlight out of it.
touch "$work/esp/.metadata_never_index"
out="$(hdiutil attach -nomount -readonly -imagekey diskimage-class=CRawDiskImage "$work/esp.img" 2>&1)" \
  || die "Could not open the boot files that were sent: $out"
image_dev="$(awk '/^\/dev\// {print $1; exit}' <<<"$out")"
[ -n "$image_dev" ] || die "Could not open the boot files that were sent: $out"
out="$(mount -t msdos -o rdonly "$image_dev" "$work/src" 2>&1)" || die "Could not read the boot files that were sent ($image_dev): $out"
# -X: no macOS extended attributes, which FAT cannot hold.
out="$(cp -RX "$work/src/." "$work/esp/" 2>&1)" || die "Could not copy the boot files: $out"
rm -f "$work/esp/loader/random-seed"
# Apple's Wi-Fi firmware from this Mac's macOS, for a ready-made image's
# first start. Never part of an image.
if [ -s "$work/firmware.tar" ]; then
  mkdir -p "$work/esp/muxtra/setup"
  cp -X "$work/firmware.tar" "$work/esp/muxtra/setup/firmware.tar" || die "Could not copy Apple's Wi-Fi firmware."
fi
# Muxtra's first start makes it the startup disk (see muxtra-startup-disk).
mkdir -p "$work/esp/muxtra" && touch "$work/esp/muxtra/make-startup-disk"
if [ "$MODE" = whole ]; then
  { echo "# muxtra poof --whole-drive: at Muxtra's first start, once it is the"
    echo "# startup disk, the partitions marked erase are erased. Delete this"
    echo "# file before that start to keep macOS."
    cat "$work/take"; } >"$work/esp/muxtra/take-whole-drive"
fi
for entry in "$work"/esp/loader/entries/muxtra-*.conf; do
  [ -e "$entry" ] || die "The boot files have no Muxtra entry."
  MUXTRA_NAMES="$names${KERNEL_ARGS:+ $KERNEL_ARGS}" /usr/bin/perl -pi -e 's/^(options .*)$/$1 muxtra.name=$ENV{MUXTRA_NAMES}/' "$entry"
done
[ -s "$work/esp/EFI/BOOT/BOOTX64.EFI" ] || die "The boot files have no bootloader."
sync
umount "$work/src"
umount "$work/esp"

# ---------------------------------------------------------------------------
step 5 "Done"
echo "MUXTRA-DONE $esp"
