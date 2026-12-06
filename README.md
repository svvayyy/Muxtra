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
- `muxtra wifi` saves Wi-Fi networks (only the derived key is stored), and `muxtra tailscale login` signs the Mac in to Tailscale with a link.
- The default `agent` starter installs Claude Code and Codex. `muxtra claude login` and `muxtra codex login` sign them in to your account with a link, with no API keys stored anywhere.
- Every command has a plain mode for agents, and `--json` where it reports results.

Tested on real hardware, booting from USB and joining Wi-Fi on their own:

- 15-inch MacBook Pro, 2016 (`MacBookPro13,3`, T1), also signed in to Tailscale
- 16-inch MacBook Pro, 2019 (`MacBookPro16,1`, T2): built-in keyboard, trackpad and Wi-Fi work, and every `muxtra check --real` row passed
- 21.5-inch iMac, Mid 2014 (`iMac14,4`, no T chip), also running from a 1 TB USB hard drive: every `muxtra check --real` row passed, `muxtra update` switched slots, and an update whose kernel could not start went back to the working slot after three tries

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
