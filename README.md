# Muxtra

A Linux base for Intel Macs, built for AI agents.

Muxtra handles the hard part of running Linux on a Mac (drivers, firmware, and model-specific quirks) and gives you a clean, modular base to build your own OS on top of. It is designed so that an AI coding agent can change it safely, and so that you can trust the result without reading every line of code.

> **Status:** early development. Muxtra builds, checks, and boots on real hardware, but there is no release yet. The first release, **Muxtra 1.0 "Aphelion"**, targets Intel Macs.

## What works today

- `muxtra new` starts a `muxtra.toml` from a ready-made starter.
- `muxtra build` turns it into a Debian system image in a hidden builder VM.
- `muxtra check` boots the image in a virtual Mac and reports what works in plain English. `muxtra check --real` runs the same report on the real Mac over SSH.
- `muxtra poof` puts the image on a USB stick for the Mac to boot from. `muxtra poof --host <mac> --next-to-macos` puts it on a Mac's own drive next to macOS, over the network, with no USB drive or cable: macOS keeps its files. The first start takes the Option key once; from then on Muxtra is the startup disk, and `sudo muxtra-slot startup-disk before` makes macOS the startup disk again. Installing next to macOS needs macOS 12 or newer. FileVault can stay on: macOS stays encrypted, and Muxtra's part of the drive is separate from it. On T2 Macs, turn Secure Boot off in Startup Security Utility first and pass `--secure-boot-off`.
- `muxtra poof --host <mac> --whole-drive` gives Muxtra the Mac's whole internal drive. macOS cannot erase the drive it runs from, so Muxtra goes next to macOS first. Its first start makes it the startup disk, erases macOS and everything else that was on the drive (after checking that the drive is exactly as the install left it), restarts once, and moves home into the freed space. The command says what will be erased and asks you to type the Mac's name (or `--yes`).
- `muxtra update` sends a new build to a Mac that already runs Muxtra, over SSH. It goes into the system slot that is not running and gets three tries to start. If it never comes up, the Mac goes back to the slot that worked, on its own. Home folders, Wi-Fi networks, the Tailscale sign-in and the Mac's SSH identity carry over.
- The kernel, the bootloader and the SSH settings are locked by default (`locked` in muxtra.toml). On the Mac, the boot partition is read-only, and `apt`, `bootctl` and kernel updates refuse to change them, even with sudo. The SSH server reads only Muxtra's own settings, the keys from muxtra.toml always let you in, and those files cannot be changed, so an agent cannot lock you out. `muxtra unlock kernel` (or `bootloader`, or `ssh`; run on your own Mac, after you say yes) opens them for an hour or until the next restart, and `muxtra lock` closes them again. `muxtra update` works while they are locked. See [What locks protect against](#what-locks-protect-against).
- Wi-Fi stays awake, so other machines can always reach the Mac, even after it sat idle (`wifi_power_save = true` under `[hardware]` lets it doze to save power). `bluetooth = true` there adds Bluetooth; it is off by default. The screen turns off after 10 minutes with no typing, and a key press turns it back on (`screen_off_minutes` there sets how long; 0 keeps it on). Closing the lid does not put the Mac to sleep, so agents keep working with it shut (`sleep_on_lid_close = true` there makes it sleep).
- `muxtra wifi` saves Wi-Fi networks (only the derived key is stored), and `muxtra tailscale login` signs the Mac in to Tailscale with a link. With an Ethernet cable and Wi-Fi both connected, traffic goes over the cable and Wi-Fi is the backup; `muxtra check --real` says which one is used.
- The default `agent` starter installs Claude Code and Codex. `muxtra claude login` and `muxtra codex login` sign them in to your account with a link, with no API keys stored anywhere.
- Every command has a plain mode for agents, and `--json` where it reports results.

Tested on real hardware, booting from USB and joining Wi-Fi on their own:

- 15-inch MacBook Pro, 2016 (`MacBookPro13,3`, T1), also signed in to Tailscale
- 16-inch MacBook Pro, 2019 (`MacBookPro16,1`, T2): built-in keyboard, trackpad and Wi-Fi work, and every `muxtra check --real` row passed
- 21.5-inch iMac, Mid 2014 (`iMac14,4`, no T chip), also running from a 1 TB USB hard drive: every `muxtra check --real` row passed, `muxtra update` switched slots, and an update whose kernel could not start went back to the working slot after three tries

## What locks protect against

Locks are for AI agents and accidents, so that a Mac running Muxtra keeps starting no matter what an agent does with sudo.

- **The usual tools refuse.** Writing to the boot partition, `bootctl install`, `apt` changing the kernel or removing the bootloader, and new initrds from `update-initramfs` all stop with a message that says how a person unlocks it.
- **You keep your way in.** With `ssh` locked, the SSH server starts with Muxtra's own settings (`/etc/muxtra/ssh/sshd_config`) and nothing else: changes to `/etc/ssh/sshd_config`, new files in `/etc/ssh/sshd_config.d/`, options in `/etc/default/ssh` and the "do not run" file do not reach it. The keys from muxtra.toml are kept in `/etc/muxtra/ssh/authorized_keys/`, so they still work if `~/.ssh` is deleted or overwritten (keys you add to `~/.ssh/authorized_keys` work too). Those files, the SSH server's start-up settings, and the lock list and approvers themselves are immutable, so writing to them fails even as root. `apt` refuses to remove the SSH server, and a restart turns it back on if it was disabled or masked.
- **Only you can unlock.** `muxtra unlock` signs a one-time approval on your own Mac with your SSH key (one of the keys in muxtra.toml), and the Mac checks that signature. The private key never leaves your Mac, so an agent on the box cannot approve itself. A new kernel from `muxtra update` carries the same kind of approval.
- **Getting around it shows.** Muxtra keeps a fingerprint of the boot files each time it writes them, and `muxtra check --real` reports any change it did not make.

What locks are not: a wall against root. Root on the Mac owns its own drive. An agent that sets out to get around the lock (remount the boot partition, clear the immutable flag with `chattr -i`, edit Muxtra's scripts, write to the drive directly) can, and a determined one could also rewrite the fingerprint, so a clean report means the usual paths held, not that nothing happened. A real wall would need Secure Boot with your own keys, which Intel Macs do not offer (T2 Macs only trust Apple's and Microsoft's keys), or a read-only, verified system slot, which may come later as an option.

The SSH lock also does not cover everything that can keep you out: stopping or killing the SSH server (a restart brings it back), a firewall rule, changing the Wi-Fi or network settings, or changing your account itself (its shell, its expiry, or removing it). Those are things root can do on any Linux system; the lock is for the SSH server's settings and your keys, where most accidental lock-outs happen.

## Goals

- **Mac hardware, handled.** A per-model hardware database and tested drivers for Intel Macs, including T1 and T2 models.
- **One manifest.** A single file describes the whole system: the target Mac, the modules, and what runs at boot.
- **Swappable modules.** Every module lives in its own folder with a clear contract: what it provides, what it needs, and how it is tested.
- **Proof, not diffs.** One command builds the system, boots it in a virtual machine, and reports what works in plain English.
- **Hard to brick.** A/B boot with automatic rollback. Risky modules are locked until you unlock them on purpose.

## Not yet

- Apple Silicon support. It is planned after the Intel release.
- On T2 Macs, starting Muxtra from an external drive always takes the Option key at startup: Apple's security chip does not let any system choose an external drive for the next restart.
- Updates on a USB stick: an 8 GB stick only has room for one system slot, so it cannot take updates.
- Rollback from an external drive that is not the Mac's startup disk. The first try of an update starts the Muxtra drive, but if it fails, the Mac starts its usual startup disk next. Make the Muxtra drive the startup disk to get automatic rollback.
- Releases, installers, or images you can download.

## Thanks

T2 Macs work thanks to the [t2linux](https://wiki.t2linux.org) project: Muxtra builds their [t2bce](https://github.com/deqrocks/t2bce) driver for the keyboard, trackpad and audio, and its Wi-Fi firmware step is a port of their firmware script.

## License

Muxtra's own code is dual licensed under [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), at your option. Linux kernel patches are licensed under GPL-2.0, the same as the kernel itself.
