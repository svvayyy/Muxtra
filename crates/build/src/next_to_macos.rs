//! `muxtra poof --host <mac> --next-to-macos`: Muxtra on a Mac's own drive,
//! next to macOS, sent over SSH. No USB drive and no cable.
//!
//! The work on the Mac is done by assets/next-to-macos.sh, which only uses
//! what every Mac has. This module holds the pure parts: the command that
//! starts it, sizes, and the stream it reads. Tested without a Mac.

use std::fmt;

/// The script that runs on the Mac, as root.
pub const SCRIPT: &str = include_str!("../assets/next-to-macos.sh");

/// What Muxtra gets when --size is not given.
pub const DEFAULT_BYTES: u64 = 64_000_000_000;

/// What a whole-drive install starts with: as little as possible, because
/// home moves into macOS's space and grows at Muxtra's first start, and the
/// space it started in is left over.
pub const WHOLE_DRIVE_BYTES: u64 = MIN_BYTES;

/// Smallest --size: a boot partition, two system slots and a little home.
pub const MIN_BYTES: u64 = 16_000_000_000;

/// Every offset and length in the stream is a multiple of this, so raw
/// writes work on drives with 4096-byte sectors.
pub const ALIGN: u64 = 1024 * 1024;

/// Drives report sectors of up to this size.
pub const MAX_SECTOR: u64 = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SizeError(pub String);

impl fmt::Display for SizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SizeError {}

/// Reads a size like "64g", "64GB", "100" (gigabytes) or "1t". Gigabytes
/// are 1,000,000,000 bytes, as macOS counts them.
pub fn parse_size(text: &str) -> Result<u64, SizeError> {
    let t = text.trim().to_ascii_lowercase();
    let t = t.strip_suffix('b').unwrap_or(&t);
    let (number, unit) = match t.chars().last() {
        Some('g') => (&t[..t.len() - 1], 1_000_000_000u64),
        Some('t') => (&t[..t.len() - 1], 1_000_000_000_000u64),
        _ => (t, 1_000_000_000u64),
    };
    let value: f64 = number
        .trim()
        .parse()
        .map_err(|_| SizeError(format!("\"{text}\" is not a size. Use something like 64g.")))?;
    let bytes = (value * unit as f64) as u64;
    if bytes < MIN_BYTES {
        return Err(SizeError(format!(
            "Muxtra needs at least {} GB next to macOS.",
            MIN_BYTES / 1_000_000_000
        )));
    }
    Ok(bytes)
}

/// The shell command for SSH: writes the script to a temporary file on the
/// Mac and runs it as root. With `password`, sudo reads the password from
/// the first line of stdin (and only that line); without, sudo must not
/// need one.
///
/// With `whole`, the script also writes the list of everything else on the
/// drive for Muxtra's first start to erase (see `muxtra poof --whole-drive`).
/// `kernel_args` are this model's kernel options for a ready-made image,
/// added to its boot entry (checked with [`crate::setup::is_kernel_arg`]).
///
/// The same command runs the install on the Mac itself, under `bash -c`.
pub fn remote_command(
    model: &str,
    bytes: u64,
    root: u64,
    home: u64,
    password: bool,
    whole: bool,
    kernel_args: &[String],
) -> String {
    let sudo = if password {
        "sudo -k -S -p ''"
    } else {
        "sudo -n"
    };
    let args: Vec<&str> = kernel_args
        .iter()
        .map(String::as_str)
        .filter(|a| crate::setup::is_kernel_arg(a))
        .collect();
    format!(
        "f=$(mktemp /tmp/muxtra-install.XXXXXX) && echo {} | base64 -D > \"$f\" && {sudo} /bin/bash \"$f\" {} {bytes} {root} {home} {} {}; rc=$?; rm -f \"$f\"; exit $rc",
        crate::base64(SCRIPT.as_bytes()),
        crate::quote(model),
        if whole { "whole" } else { "next" },
        crate::quote(&args.join(" "))
    )
}

/// Turns data extents of one partition into what is sent: rounded out to
/// whole [`ALIGN`] blocks, merged, and kept inside `size` rounded down to
/// [`MAX_SECTOR`]. Returns (offset, length) pairs and that usable size.
pub fn plan_extents(extents: &[(u64, u64)], size: u64) -> (Vec<(u64, u64)>, u64) {
    let usable = size / MAX_SECTOR * MAX_SECTOR;
    let mut out: Vec<(u64, u64)> = Vec::new();
    for &(start, end) in extents {
        let s = start / ALIGN * ALIGN;
        let e = end.div_ceil(ALIGN).saturating_mul(ALIGN).min(usable);
        if s >= e {
            continue;
        }
        match out.last_mut() {
            Some(last) if s <= last.0 + last.1 => {
                let end = (last.0 + last.1).max(e);
                last.1 = end - last.0;
            }
            _ => out.push((s, e - s)),
        }
    }
    (out, usable)
}

/// The oldest macOS the install runs on. The script reads diskutil's
/// answers with `plutil -extract KEY raw`, which first appeared in macOS 12.
/// Everything else it uses (diskutil addPartition and apfs resizeContainer,
/// newfs_msdos, hdiutil, cp -X, base64 -D, Perl with Digest::SHA) is older.
pub const MIN_MACOS: u32 = 12;

/// Shell for SSH, run as the person (no sudo needed): what the CLI checks
/// before it builds or changes anything. One `key=value` per line.
pub const PRECHECK: &str = r#"echo "model=$(sysctl -n hw.model)"
echo "arm64=$(sysctl -n hw.optional.arm64 2>/dev/null)"
echo "macos=$(sw_vers -productVersion)"
if sudo -n true 2>/dev/null; then echo sudo=nopass; else echo sudo=pass; fi
if diskutil list | grep -q 4F68BCE3-E8CD-4DB1-96E7-FBCAF984B709; then echo installed=yes; else echo installed=no; fi
echo "filevault=$(fdesetup status 2>/dev/null | tr '\n' ' ')"
if system_profiler SPiBridgeDataType 2>/dev/null | grep -q 'T2 '; then echo t2=yes; else echo t2=no; fi
store=$(diskutil info -plist / | plutil -extract APFSPhysicalStores.0.APFSPhysicalStore raw -o - - 2>/dev/null)
if [ -n "$store" ]; then
  limits=$(diskutil apfs resizeContainer "$store" limits -plist 2>/dev/null)
  echo "current=$(plutil -extract CurrentSize raw -o - - <<<"$limits" 2>/dev/null)"
  echo "minimum=$(plutil -extract MinimumSizePreferred raw -o - - <<<"$limits" 2>/dev/null)"
fi
container=$(diskutil info -plist / | plutil -extract APFSContainerReference raw -o - - 2>/dev/null)
if [ -n "$container" ]; then
  volumes=$(diskutil list -plist "$container")
  i=0
  while v=$(plutil -extract "AllDisksAndPartitions.0.APFSVolumes.$i.VolumeName" raw -o - - <<<"$volumes" 2>/dev/null); do
    echo "volume=$v"
    i=$((i + 1))
  done
fi
true"#;

/// FileVault, as `fdesetup status` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileVault {
    Off,
    On,
    /// Turning on or off right now, with the percent done if known.
    Busy {
        encrypting: bool,
        percent: Option<String>,
    },
    Unknown,
}

impl FileVault {
    pub fn parse(status: &str) -> Self {
        let percent = status
            .split("Percent completed = ")
            .nth(1)
            .and_then(|r| r.split_whitespace().next())
            .map(|p| p.trim_end_matches('.').to_string());
        if status.contains("Encryption in progress") {
            FileVault::Busy {
                encrypting: true,
                percent,
            }
        } else if status.contains("Decryption in progress") {
            FileVault::Busy {
                encrypting: false,
                percent,
            }
        } else if status.contains("FileVault is On") {
            FileVault::On
        } else if status.contains("FileVault is Off") {
            FileVault::Off
        } else {
            FileVault::Unknown
        }
    }
}

/// What the CLI learns about the Mac (see [`PRECHECK`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacFacts {
    pub model: String,
    pub macos: String,
    pub sudo_needs_password: bool,
    /// A Mac with Apple silicon, which Muxtra does not run on yet.
    pub apple_silicon: bool,
    pub installed: bool,
    pub filevault: FileVault,
    pub t2: bool,
    /// Size of macOS's APFS container and the smallest macOS accepts.
    pub current: Option<u64>,
    pub minimum: Option<u64>,
    /// Names of the volumes in macOS's APFS container.
    pub volumes: Vec<String>,
}

impl MacFacts {
    pub fn parse(text: &str) -> Self {
        let get = |key: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
                .unwrap_or("")
                .trim()
                .to_string()
        };
        MacFacts {
            model: get("model"),
            macos: get("macos"),
            sudo_needs_password: get("sudo") != "nopass",
            apple_silicon: get("arm64") == "1",
            installed: get("installed") == "yes",
            filevault: FileVault::parse(&get("filevault")),
            t2: get("t2") == "yes",
            current: get("current").parse().ok(),
            minimum: get("minimum").parse().ok(),
            volumes: text
                .lines()
                .filter_map(|l| l.strip_prefix("volume="))
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .collect(),
        }
    }
}

/// The major version of a macOS version like "15.8.2".
pub fn macos_major(version: &str) -> Option<u32> {
    version.trim().split('.').next()?.parse().ok()
}

const GB: u64 = 1_000_000_000;

/// How much macOS can give: the room between its container's size and the
/// smallest macOS accepts, in whole gigabytes (rounded down).
fn spare_gb(current: u64, minimum: u64) -> u64 {
    current.saturating_sub(minimum) / GB
}

/// Says no, in plain English, to anything that would stop the install or
/// leave a Mac that cannot start Muxtra. Otherwise returns notes to show
/// before going ahead. `model` is the Mac muxtra.toml is for, `t2_known`
/// whether Muxtra's hardware list says that model has a T2 chip.
pub fn review(
    host: &str,
    facts: &MacFacts,
    model: &str,
    t2_known: bool,
    bytes: u64,
    secure_boot_off: bool,
) -> Result<Vec<String>, String> {
    if facts.apple_silicon {
        return Err(format!(
            "{host} has Apple silicon. Muxtra runs on Intel Macs only for now."
        ));
    }
    if facts.model != model {
        return Err(format!(
            "{host} is a {}, but muxtra.toml is for a {model}. Change mac = \"{}\" in muxtra.toml and run again.",
            facts.model, facts.model
        ));
    }
    match macos_major(&facts.macos) {
        Some(major) if major >= MIN_MACOS => {}
        _ => {
            return Err(format!(
                "{host} runs macOS {}. Putting Muxtra next to macOS needs macOS {MIN_MACOS} (Monterey) or newer. Update macOS in System Settings if this Mac can, or put Muxtra on a USB drive with `muxtra poof` instead.",
                if facts.macos.is_empty() {
                    "of an unknown version"
                } else {
                    &facts.macos
                }
            ));
        }
    }
    if facts.installed {
        return Err(format!(
            "Muxtra is already on {host}'s drive. Use `muxtra update` to put a new build on it."
        ));
    }
    let mut notes = Vec::new();
    match &facts.filevault {
        FileVault::Busy {
            encrypting,
            percent,
        } => {
            let done = percent
                .as_deref()
                .map(|p| format!(" ({p}% done)"))
                .unwrap_or_default();
            return Err(format!(
                "FileVault is still {} {host}'s drive{done}. macOS cannot make room while that runs. Wait until it finishes (System Settings, Privacy & Security, FileVault), then run again.",
                if *encrypting { "encrypting" } else { "decrypting" }
            ));
        }
        FileVault::On => notes.push(
            "FileVault is on. macOS stays encrypted and keeps working as before. Muxtra's part of the drive is separate, so FileVault does not cover it.".to_string(),
        ),
        FileVault::Off | FileVault::Unknown => {}
    }
    if let (Some(current), Some(minimum)) = (facts.current, facts.minimum) {
        let spare = spare_gb(current, minimum);
        let need = MIN_BYTES / GB;
        if spare < need {
            return Err(format!(
                "{host}'s drive is too full. macOS needs {} GB of its {} GB, which leaves {spare} GB, and Muxtra needs at least {need} GB. Free up at least {} GB in macOS (System Settings, General, Storage), then run again. Deleted files can stay in local Time Machine snapshots for a day; `tmutil listlocalsnapshots /` lists them.",
                minimum.div_ceil(GB),
                (current + GB / 2) / GB,
                need - spare
            ));
        }
        if bytes > current.saturating_sub(minimum) {
            return Err(format!(
                "{host} can give Muxtra at most {spare} GB: macOS needs {} GB of its {} GB. Run again with --size {spare}g, or free up space in macOS (System Settings, General, Storage).",
                minimum.div_ceil(GB),
                (current + GB / 2) / GB
            ));
        }
    }
    if facts.t2 || t2_known {
        if !secure_boot_off {
            return Err(format!(
                "{host} has Apple's T2 chip. Its Secure Boot starts only macOS and Windows, so it would refuse to start Muxtra. Turn it off first: restart {host} holding Command and R until the Apple logo shows, choose Utilities, then Startup Security Utility, sign in, and pick \"No Security\". Restart into macOS and run this again with --secure-boot-off."
            ));
        }
        notes.push(format!(
            "{host} has a T2 chip. It may not let Muxtra make itself the startup disk. If {host} starts macOS after Muxtra's first start, hold Option at startup and pick \"EFI Boot\"."
        ));
    }
    Ok(notes)
}

/// macOS's own helper volumes, left out when telling people what is erased.
const SYSTEM_VOLUMES: &[&str] = &["Preboot", "Recovery", "VM", "Update"];

/// What `--whole-drive` erases, in words, for the confirmation.
pub fn erase_summary(host: &str, facts: &MacFacts) -> String {
    let mut names: Vec<&str> = Vec::new();
    for v in &facts.volumes {
        if !SYSTEM_VOLUMES.contains(&v.as_str()) && !names.contains(&v.as_str()) {
            names.push(v);
        }
    }
    let volumes = if names.is_empty() {
        String::new()
    } else {
        format!(
            " (its volumes: {})",
            names
                .iter()
                .map(|n| format!("\"{n}\""))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    format!(
        "This ERASES {host}'s whole internal drive: macOS {}{volumes}, every file and app on it, any backups stored on it, and the drive's own EFI partition (on Macs that run macOS through OpenCore, that is what starts macOS). Nothing is erased now: Muxtra goes next to macOS first, and its first start erases the rest, once it is the startup disk. Getting macOS back afterwards means reinstalling it from Recovery or a USB installer.",
        facts.macos
    )
}

/// Stream lines. See the script for the format.
pub fn part_header(name: &str, size: u64) -> String {
    format!("S {name} {size}\n")
}
pub fn data_header(offset: u64, length: u64) -> String {
    format!("D {offset} {length}\n")
}
pub fn part_end(sha256: &str) -> String {
    format!("E {sha256}\n")
}
pub const STREAM_END: &str = "Q\n";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(parse_size("64g").unwrap(), 64_000_000_000);
        assert_eq!(parse_size("64GB").unwrap(), 64_000_000_000);
        assert_eq!(parse_size("100").unwrap(), 100_000_000_000);
        assert_eq!(parse_size("1t").unwrap(), 1_000_000_000_000);
        assert_eq!(parse_size("20.5g").unwrap(), 20_500_000_000);
        assert!(parse_size("8g").unwrap_err().0.contains("at least 16 GB"));
        assert!(parse_size("lots").unwrap_err().0.contains("not a size"));
    }

    #[test]
    fn extents_are_aligned_merged_and_inside_the_partition() {
        let mib = ALIGN;
        let size = 1_609_547_264; // a home partition that is not 4096-aligned
        let (out, usable) = plan_extents(
            &[
                (0, 4096),
                (mib + 10, mib + 20),
                (mib + 30, 2 * mib),
                (size - 512, size),
            ],
            size,
        );
        assert_eq!(usable % MAX_SECTOR, 0);
        assert!(usable <= size && size - usable < MAX_SECTOR);
        assert_eq!(out[0], (0, 2 * mib));
        let (off, len) = *out.last().unwrap();
        assert_eq!(off % mib, 0);
        assert_eq!(off + len, usable);
        for (o, l) in &out {
            assert_eq!(o % MAX_SECTOR, 0);
            assert_eq!(l % MAX_SECTOR, 0);
        }
    }

    #[test]
    fn the_command_runs_the_script_as_root() {
        let cmd = remote_command(
            "MacBookPro13,3",
            64_000_000_000,
            4 << 30,
            1 << 30,
            false,
            false,
            &[],
        );
        assert!(cmd.contains("base64 -D"));
        assert!(cmd.contains(&crate::base64(SCRIPT.as_bytes())));
        assert!(cmd.contains("sudo -n /bin/bash"));
        assert!(cmd.contains("'MacBookPro13,3' 64000000000 4294967296 1073741824 next ''"));
        assert!(cmd.ends_with("exit $rc"));
        let cmd = remote_command("MacBookPro13,3", 64_000_000_000, 1, 1, true, false, &[]);
        assert!(cmd.contains("sudo -k -S -p ''"));
        assert!(cmd.contains("64000000000 1 1 next ''; rc=$?"));
        let cmd = remote_command("MacBookPro13,3", 16_000_000_000, 1, 1, false, true, &[]);
        assert!(cmd.contains("16000000000 1 1 whole ''; rc=$?"));
        // A ready-made image gets this model's kernel options; anything
        // that is not a plain option is dropped.
        let cmd = remote_command(
            "MacBookPro16,1",
            16_000_000_000,
            1,
            1,
            false,
            false,
            &[
                "module_blacklist=intel_lpss_pci,intel_lpss_acpi".into(),
                "x;reboot".into(),
                "video=eDP-1:1440x900".into(),
            ],
        );
        assert!(cmd.contains("1 1 next 'module_blacklist=intel_lpss_pci,intel_lpss_acpi'; rc=$?"));
    }

    fn silo() -> MacFacts {
        MacFacts::parse(
            "model=MacBookPro13,3\nmacos=15.8.2\nsudo=pass\ninstalled=no\nfilevault=FileVault is Off. \nt2=no\ncurrent=499963170816\nminimum=430686234214\n",
        )
    }

    fn check(facts: &MacFacts, bytes: u64, secure_boot_off: bool) -> Result<Vec<String>, String> {
        review(
            "mac",
            facts,
            "MacBookPro13,3",
            false,
            bytes,
            secure_boot_off,
        )
    }

    #[test]
    fn facts_are_read_from_the_precheck() {
        let f = silo();
        assert_eq!(f.model, "MacBookPro13,3");
        assert_eq!(f.macos, "15.8.2");
        assert!(f.sudo_needs_password && !f.installed && !f.t2);
        assert_eq!(f.filevault, FileVault::Off);
        assert_eq!(f.current, Some(499_963_170_816));
        assert_eq!(f.minimum, Some(430_686_234_214));
        assert_eq!(check(&f, DEFAULT_BYTES, false), Ok(vec![]));
        // Missing lines (old macOS without plutil raw) are not a crash.
        let old = MacFacts::parse("model=MacBookPro13,3\nmacos=11.7.10\n");
        assert_eq!(old.current, None);
        assert!(old.sudo_needs_password);
    }

    #[test]
    fn older_macos_is_refused_before_anything_changes() {
        for v in ["11.7.10", "10.15.7", ""] {
            let mut f = silo();
            f.macos = v.to_string();
            let why = check(&f, DEFAULT_BYTES, false).unwrap_err();
            assert!(why.contains("needs macOS 12 (Monterey) or newer"), "{why}");
            assert!(why.contains("USB drive"), "{why}");
        }
        for v in ["12.0", "12.7.6", "13.6", "14.7.1", "26.1"] {
            let mut f = silo();
            f.macos = v.to_string();
            assert!(check(&f, DEFAULT_BYTES, false).is_ok(), "{v}");
        }
    }

    #[test]
    fn apple_silicon_is_refused() {
        let mut f = silo();
        f.apple_silicon = true;
        assert!(
            check(&f, DEFAULT_BYTES, false)
                .unwrap_err()
                .contains("Apple silicon")
        );
        assert!(!silo().apple_silicon);
        assert!(
            MacFacts::parse(
                "arm64=1
"
            )
            .apple_silicon
        );
    }

    #[test]
    fn wrong_model_and_existing_install_are_refused() {
        let mut f = silo();
        f.model = "MacBookPro16,1".into();
        assert!(
            check(&f, DEFAULT_BYTES, false)
                .unwrap_err()
                .contains("Change mac = \"MacBookPro16,1\"")
        );
        let mut f = silo();
        f.installed = true;
        assert!(
            check(&f, DEFAULT_BYTES, false)
                .unwrap_err()
                .contains("muxtra update")
        );
    }

    #[test]
    fn filevault() {
        assert_eq!(FileVault::parse("FileVault is Off. "), FileVault::Off);
        assert_eq!(FileVault::parse("FileVault is On. "), FileVault::On);
        assert_eq!(FileVault::parse(""), FileVault::Unknown);
        let busy =
            FileVault::parse("FileVault is On. Encryption in progress: Percent completed = 42.17 ");
        assert_eq!(
            busy,
            FileVault::Busy {
                encrypting: true,
                percent: Some("42.17".into())
            }
        );
        let mut f = silo();
        f.filevault = busy;
        let why = check(&f, DEFAULT_BYTES, false).unwrap_err();
        assert!(
            why.contains("still encrypting mac's drive (42.17% done)"),
            "{why}"
        );
        f.filevault =
            FileVault::parse("FileVault is Off. Decryption in progress: Percent completed = 3 ");
        assert!(
            check(&f, DEFAULT_BYTES, false)
                .unwrap_err()
                .contains("still decrypting")
        );
        f.filevault = FileVault::On;
        let notes = check(&f, DEFAULT_BYTES, false).unwrap();
        assert!(
            notes[0].contains("FileVault is on. macOS stays encrypted"),
            "{notes:?}"
        );
    }

    #[test]
    fn a_nearly_full_drive_gets_exact_numbers() {
        // 500 GB container, macOS needs 490.2 GB: 9 GB spare.
        let mut f = silo();
        f.current = Some(500_000_000_000);
        f.minimum = Some(490_200_000_000);
        assert_eq!(
            check(&f, DEFAULT_BYTES, false).unwrap_err(),
            "mac's drive is too full. macOS needs 491 GB of its 500 GB, which leaves 9 GB, and Muxtra needs at least 16 GB. Free up at least 7 GB in macOS (System Settings, General, Storage), then run again. Deleted files can stay in local Time Machine snapshots for a day; `tmutil listlocalsnapshots /` lists them."
        );
        // 40 GB spare: the default 64 GB is too much, 40 is fine.
        f.minimum = Some(460_000_000_000);
        assert_eq!(
            check(&f, DEFAULT_BYTES, false).unwrap_err(),
            "mac can give Muxtra at most 40 GB: macOS needs 460 GB of its 500 GB. Run again with --size 40g, or free up space in macOS (System Settings, General, Storage)."
        );
        assert!(check(&f, 40 * GB, false).is_ok());
        assert!(check(&f, 41 * GB, false).is_err());
        // A real 500 GB drive (as diskutil reports it): the numbers add up.
        let f = silo();
        assert_eq!(
            check(&f, 70 * GB, false).unwrap_err(),
            "mac can give Muxtra at most 69 GB: macOS needs 431 GB of its 500 GB. Run again with --size 69g, or free up space in macOS (System Settings, General, Storage)."
        );
        assert!(check(&f, 69 * GB, false).is_ok());
        let mut f = silo();
        // Unknown sizes are left to the script on the Mac.
        f.current = None;
        assert!(check(&f, DEFAULT_BYTES, false).is_ok());
    }

    #[test]
    fn t2_macs_need_secure_boot_off() {
        let mut f = silo();
        f.t2 = true;
        let why = check(&f, DEFAULT_BYTES, false).unwrap_err();
        assert!(
            why.contains("T2 chip") && why.contains("Startup Security Utility"),
            "{why}"
        );
        assert!(
            why.contains("No Security") && why.contains("--secure-boot-off"),
            "{why}"
        );
        let notes = check(&f, DEFAULT_BYTES, true).unwrap();
        assert!(notes[0].contains("may not let Muxtra make itself the startup disk"));
        // Muxtra's own list counts too, even if the Mac did not say.
        let f = silo();
        assert!(review("mac", &f, "MacBookPro13,3", true, DEFAULT_BYTES, false).is_err());
    }

    #[test]
    fn whole_drive_says_what_it_erases() {
        let f = MacFacts::parse(
            "model=MacBookPro13,3\nmacos=15.8.2\nvolume=Macintosh HD - Data\nvolume=Preboot\nvolume=Recovery\nvolume=VM\nvolume=Macintosh HD\nvolume=Macintosh HD\nvolume=Update\nvolume=Backups\n",
        );
        let text = erase_summary("mac", &f);
        assert!(text.starts_with("This ERASES mac's whole internal drive: macOS 15.8.2 (its volumes: \"Macintosh HD - Data\", \"Macintosh HD\", \"Backups\")"), "{text}");
        assert!(text.contains("Nothing is erased now"));
        assert!(text.contains("EFI partition"));
        // The script writes the list for Muxtra's first start, only in whole mode.
        assert!(SCRIPT.contains("MODE=\"${5:-next}\""));
        assert!(SCRIPT.contains("take-whole-drive"));
        assert!(SCRIPT.contains("echo \"erase $uuid $id\""));
        assert_eq!(WHOLE_DRIVE_BYTES, MIN_BYTES);
    }

    #[test]
    fn the_script_refuses_old_macos_and_full_drives_itself() {
        assert!(SCRIPT.contains(&format!("-lt {MIN_MACOS} ]")));
        assert!(SCRIPT.contains("drive is too full"));
        assert!(PRECHECK.contains("fdesetup status"));
        assert!(PRECHECK.contains("SPiBridgeDataType"));
    }

    #[test]
    fn script_and_stream_agree() {
        for tag in ["S ", "D ", "E ", "\"Q\""] {
            assert!(SCRIPT.contains(tag), "{tag}");
        }
        assert!(part_header("root", 5).starts_with("S root 5"));
        assert_eq!(data_header(1, 2), "D 1 2\n");
        assert_eq!(part_end("ab"), "E ab\n");
        assert!(SCRIPT.contains("MUXTRA-STEP $1/$TOTAL_STEPS $2"));
        assert!(SCRIPT.contains("MUXTRA-DONE"));
    }
}
