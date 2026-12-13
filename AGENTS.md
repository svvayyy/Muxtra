# AGENTS.md

Guidance for AI agents (and people) working on the Muxtra repository itself.

## What Muxtra is

A Linux base for Intel Macs, built for AI agents. A `muxtra.toml` manifest describes a whole system. The `muxtra` command turns it into a Debian image, checks it in a virtual machine, and puts it on a Mac.

Macs that cannot build (Intel Macs, which have no easy QEMU) install a **ready-made image** instead: one per family of Macs (`intel` without a T2 chip, `t2`), built from the same `builder.sh` by the release pipeline and published with each release. `muxtra poof --next-to-macos` (or `--whole-drive`) run on the Mac itself downloads the one for its own version, checks its SHA-256, and writes the person's settings into it. Its first start applies them (see `muxtra-setup`).

## Layout

| Path | What lives there |
|---|---|
| `crates/manifest` | Reads and checks `muxtra.toml`. No disk or network access. |
| `crates/build` | Turns a manifest into settings for the builder VM, and reads its progress back. No disk or network access. |
| `crates/build/assets/builder.sh` | Runs inside the hidden Debian VM and writes the disk image. Its `MUXTRA-STEP` markers are read by the CLI. |
| `crates/build/assets/next-to-macos.sh` | Runs on a Mac running macOS, as root, for `muxtra poof --host --next-to-macos`: makes room, receives the system, sets up the boot partition. Only uses what every Mac has. |
| `crates/build/assets/muxtra-setup` | The first start of a ready-made image, on the Mac (`/usr/lib/muxtra/setup`): reads the settings the installer wrote on the boot partition (`muxtra/setup/settings`, format in `crates/build/src/setup.rs`), sets up name, user, keys, Wi-Fi and locks before SSH starts, wipes the settings, then builds drivers and sets up the coding agents in the background until done. |
| `crates/build/assets/muxtra-slot` | Runs on the Mac: installs updates into the other system slot, keeps one boot entry per slot, decides at boot whether an update works, and keeps the kernel, bootloader and SSH settings locked. |
| `crates/cli` | The `muxtra` command: `new`, `build`, `check`, `poof` (quiet alias `flash`), `update`, `passwd`, `wifi`, `tailscale login`, `claude login`, `codex login`, and the hidden `image` (build a family's ready-made image, write settings into a copy) |
| `npm/`, `scripts/npm-packages.sh` | The npm launcher (`muxtra`) and the per-platform packages (`@muxtra/darwin-arm64`, `@muxtra/darwin-x64`, `@muxtra/linux-x64`) |
| `.github/workflows/release.yml` | On a version tag (or by hand): builds and tests the ready-made images, builds the CLI for each platform with the images' checksums built in, makes the npm packages, and a DRAFT GitHub release. `npm-publish.yml` publishes to npm, by hand only. |
| `starters/` | Ready-made manifests that `muxtra new` copies. `agent` is the default, and `base` is just the Muxtra base. |
| `site/`, `site-src/` | muxtra.dev, deployed by GitHub Pages. Run `scripts/build-site.sh` after changing either. |
| `third_party/` | Vendored code with its own license. Do not edit without updating its README. |
| `brand/` | Icon sources and exports |

## Before you commit

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

All three must pass. CI runs them on Linux and macOS.

`muxtra build` itself needs QEMU and a few minutes, so CI does not run it. After changing `builder.sh` or the build command, run a real build and boot the image (see `muxtra check`) before committing.

After changing `muxtra-slot` or the boot setup, also run `scripts/test-rollback.sh build/<name>.img`. It boots a copy of the image and proves that a good update stays and that broken ones go back. It takes about 40 minutes on Apple Silicon. `scripts/test-two-drives.sh build/<name>.img` (about 3 minutes) proves that with two Muxtra drives plugged in, everything comes from the one the Mac started from. `scripts/test-startup-disk.sh` (about 3 minutes) proves Muxtra can make itself the startup disk and put the old one back. `scripts/test-whole-drive.sh` (about 5 minutes) proves a whole-drive install: on a virtual disk laid out like a Mac's, the first start refuses a list that does not match the drive, then erases what macOS had and moves home into that space. `scripts/test-unnamed-install.sh` (about 3 minutes) proves that a system whose partitions have no names, as an install from macOS leaves them, names them itself on first boot. `scripts/test-locks.sh` (about 20 minutes) proves the locks: root cannot change the kernel, bootloader or SSH settings with the usual tools, the keys from muxtra.toml still let you in after the usual SSH setup is broken, a way around the locks is seen, an approved unlock works and locks again on its own, updates still work, when the screen turns off is not locked (10 minutes with no typing unless changed), and closing the lid does nothing (logind's live settings, and a lid switch made through `/dev/uinput` that closes while the Mac keeps running).

Images have no serial console: on a real Mac the serial port is wired to the Bluetooth chip (on a `MacBookPro13,3`, ttyS0 is the ambient light sensor and Bluetooth is on ttyS1). Every virtual Mac (in `muxtra check` and the test scripts) gets one through QEMU's `-smbios` with `VM_SERIAL_CONSOLE` (see `crates/build/src/lib.rs`), which systemd-boot adds to the kernel command line. A new test script that reads the console must pass it too.

`scripts/test-first-start.sh path/to/ready-made.img` (about 10 minutes, needs the internet) proves the first start of a ready-made image: the settings an install writes come up as the right name, user, keys, password, Wi-Fi, locks, screen-off time and lid setting (sleep, which the image itself does not do), the settings and their secrets are gone from the boot partition's blocks and from the system, the coding agents get set up, and `muxtra check` passes. Make the image with `muxtra image build --family intel --out <path>`. After changing `muxtra-setup`, the settings format, or what `builder.sh` does when `FAMILY` is set, run it.

To run all of them at once, use `scripts/test-all-vm.sh` (about 35 minutes on Apple Silicon, plus 10 for the build; about 25 minutes in all on an Intel Mac). It builds a throwaway test image from the `base` starter, then runs each test against it and prints a summary; one failure does not stop the rest. Set `MUXTRA_TEST_KEY=path/to/private-key` to sign in with a key of your own (its `.pub` goes into the image); without it, the script makes a throwaway key. `--image build/<name>.img` skips the build and tests an image you already have (then `MUXTRA_TEST_KEY` must be a key it accepts), and `--keep` leaves the project and image in place. Every test virtual Mac stops when its test ends.

The times above are for Apple Silicon, where the virtual Mac's Intel processor is emulated (QEMU's `tcg`). On an Intel Mac the tests use the processor's own virtualization (`hvf`; `kvm` on Intel or AMD Linux) and run two to four times faster: on a `MacBookPro16,1` (8-core i9, 32 GB) the whole `test-all-vm.sh` took 25 minutes, with the test image built in 2, rollback 7.5, locks 7.5 (its two 80-second unlock waits take the same time anywhere), first start 4.5 including the ready-made image's build, and the other four under 2.5 each. `scripts/vm-common.sh` picks the accelerator and finds the UEFI firmware for every test script; a new script that starts a virtual Mac sources it and uses `"${vm_accel[@]}"`, `$vm_code` and `$vm_vars` (a test enforces this). `MUXTRA_TEST_ACCEL=tcg` runs the slow path on an Intel Mac. Keep every timeout sized for `tcg`. On an Intel Mac, QEMU comes from MacPorts (`sudo port install qemu`): Homebrew no longer supports Intel Macs.

## Rules

- **Plain English.** Every message a user sees says what happened or what is wrong, and what to do next, in words a non-programmer understands.
- **Never wait on a keyboard that is not there.** Every question has a flag. With no terminal attached, use the defaults and print what was chosen.
- **Passwords never touch `muxtra.toml`.** Only a hash goes in `muxtra.secrets`, which is git-ignored and readable only by its owner. Never print, log, or test with a real password.
- **Keep starters valid.** Every file in `starters/` must parse and pass the manifest checks. A test enforces this.
- **Every default can be turned off** in the manifest.
- **`--json` output is a contract.** Other agents and apps are built on it. Every JSON result has `ok` (true or false); existing field names and meanings never change, new fields are only added. A change that would break a field needs a new field instead, and a test pins the shape.
- **Small commits.** One distinct change per commit, with a message that says why.
- **Locked means locked.** While the kernel or bootloader is locked, the Mac's boot partition is read-only. Code that runs on the Mac and writes there goes through `muxtra-slot esp-write COMMAND` (or lives in `muxtra-slot`), and after changing boot entries on purpose it runs `muxtra-slot record`. Never weaken a lock to make a test pass. The README section "What locks protect against" says what they do and do not stop; keep it true.
- **Never force a screen mode the screen does not list.** Do not put `video=<connector>:<mode>` on the kernel command line (in `hardware.rs`, a starter, a test, or by hand on a test Mac) unless that exact mode is in `/sys/class/drm/card*-<connector>/modes` on that Mac. A forced mode the panel does not list can leave the built-in screen switched off after an external screen is plugged in (seen on a `MacBookPro13,3`). Muxtra has no screen-resolution setting; a test pins that no model gets a `video=` option.
- **The screen turns off when nobody types.** After `hardware.screen_off_minutes` (10 unless muxtra.toml says otherwise, 0 for never), set at every start by `muxtra-screen-off.service` from `/etc/muxtra/screen-off-minutes` with `setterm --blank <minutes>`. A static console left on for hours showed doubled, jittering text on a `MacBookPro13,3`. It is set from the running system, never on the kernel command line (no `consoleblank=`), so it is not behind the kernel lock and is the same for custom builds, ready-made images and updates. Never use `setterm --blank force`, in code, tests or by hand on a test Mac: the screen then ignores key presses until `setterm --blank poke`.
- **Closing the lid does nothing.** An agent box keeps running with its lid shut: a logind drop-in, `/etc/systemd/logind.conf.d/muxtra-lid.conf`, sets `HandleLidSwitch` and `HandleLidSwitchExternalPower` to `ignore` (`suspend` with `hardware.sleep_on_lid_close = true`; `HandleLidSwitchDocked` stays `ignore`). Custom builds have it before logind first starts; a ready-made image's first start rewrites it from its settings and has logind read it again; an update into a ready-made image carries the running choice on. Only the lid: do not mask `sleep.target` or change the power button, and do not put sleep options on the kernel command line.
- **Locks stay honest.** The `ssh` lock keeps `/etc/muxtra/ssh/` (the SSH server's only settings, and the keys from muxtra.toml) and the ssh.service drop-in immutable. Code that changes those on purpose unlocks first (`muxtra-slot unlock ssh`, with an approval) or ships them in a new build.
- **What may not be shared stays out of ready-made images.** Claude Code is downloaded and checksum-checked at the first start, never put in an image. Broadcom's `wl` driver is built at the first start from Debian's source package, on the Macs that need it. Apple's Wi-Fi firmware is never in an image: the installer copies it from that Mac's own macOS. Codex (Apache-2.0) and t2bce (GPL, built from source) may be in an image. No image holds anything personal: no user, keys, Wi-Fi or name beyond `muxtra`.
- **Settings are secrets.** The settings file holds a password hash and Wi-Fi keys. Never print or log it. The first start copies it to `/var/lib/muxtra/setup` (root only), overwrites and deletes the copy on the boot partition at once, and drops the secrets once they are applied.
- **The note for agents on the Mac stays true.** Every image puts `/usr/share/muxtra/AGENTS.md` in the user's home as `~/AGENTS.md`, at every start, only if there is none (`muxtra-agents-note.service`; an update keeps the home folder). It tells agents what works differently on Muxtra: the slots, the locks, and that while SSH is locked, edits to `/etc/ssh` are ignored and the settings live in `/etc/muxtra/ssh/`. Change it in `builder.sh` when any of that changes.
- **This repository is public.** No personal names, emails, home network details, or machine nicknames in code, tests, docs, or commit messages. Describe test hardware by Mac model identifier.
