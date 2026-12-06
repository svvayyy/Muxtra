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
pub fn remote_command(model: &str, bytes: u64, root: u64, home: u64, password: bool) -> String {
    let sudo = if password {
        "sudo -k -S -p ''"
    } else {
        "sudo -n"
    };
    format!(
        "f=$(mktemp /tmp/muxtra-install.XXXXXX) && echo {} | base64 -D > \"$f\" && {sudo} /bin/bash \"$f\" {} {bytes} {root} {home}; rc=$?; rm -f \"$f\"; exit $rc",
        crate::base64(SCRIPT.as_bytes()),
        crate::quote(model)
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
        let cmd = remote_command("MacBookPro13,3", 64_000_000_000, 4 << 30, 1 << 30, false);
        assert!(cmd.contains("base64 -D"));
        assert!(cmd.contains(&crate::base64(SCRIPT.as_bytes())));
        assert!(cmd.contains("sudo -n /bin/bash"));
        assert!(cmd.contains("'MacBookPro13,3' 64000000000 4294967296 1073741824"));
        assert!(cmd.ends_with("exit $rc"));
        let cmd = remote_command("MacBookPro13,3", 64_000_000_000, 1, 1, true);
        assert!(cmd.contains("sudo -k -S -p ''"));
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
