//! The two system slots (A and B), as `muxtra update` sees them.
//!
//! The Mac's own `muxtra-slot` (assets/muxtra-slot) does the work: it
//! writes an update into the slot that is not running, gives it three
//! tries, and the Mac goes back to the old slot if it never starts. This
//! module reads what it reports. Pure, so it is tested without a Mac.

use crate::disk::Part;

/// The partition `muxtra update` sends: the image's system slot. Every
/// image is built into slot A; the Mac moves it to whichever slot is free.
pub fn update_partition(parts: &[Part]) -> Option<&Part> {
    parts.iter().find(|p| p.name == "muxtra-root-a")
}

/// The command that installs an update read from stdin (gzip) on the Mac.
/// `approval` is the signed approval a locked kernel needs (see `locks`).
pub fn install_command(bytes: u64, sha256: &str, approval: Option<&str>) -> String {
    let mut cmd =
        format!("gzip -dc | sudo -n muxtra-slot install --size {bytes} --sha256 {sha256}");
    if let Some(a) = approval {
        cmd.push_str(&format!(" --approval {a}"));
    }
    cmd
}

/// What `muxtra-slot status` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// 'A' or 'B'.
    pub running: char,
    /// On the first start of an update, not confirmed yet.
    pub confirming: bool,
    /// One line per slot, as the Mac said it.
    pub slots: Vec<String>,
}

/// Reads `muxtra-slot status`. None if it does not look like one.
pub fn parse_status(text: &str) -> Option<Status> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next()?;
    let rest = first.strip_prefix("Running slot ")?;
    let running = rest.chars().next().filter(|c| *c == 'A' || *c == 'B')?;
    Some(Status {
        running,
        confirming: rest.contains("not confirmed"),
        slots: lines
            .filter(|l| l.starts_with("Slot "))
            .map(String::from)
            .collect(),
    })
}

/// Whether an SSH failure (as `remote::Mac::problem` words it) means a
/// different system answered at the Mac's address. Both slots keep the
/// same SSH host keys and accept the same keys.
pub fn is_other_system(problem: &str) -> bool {
    problem.contains("new SSH identity") || problem.contains("did not accept your SSH key")
}

/// The slot an update goes into while `running` runs.
pub fn other(running: char) -> char {
    if running == 'A' { 'B' } else { 'A' }
}

/// How an update came out, after the restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The Mac runs the new slot and it passed its health check.
    Works(char),
    /// The new slot never started, so the Mac went back to this one.
    WentBack(char),
    /// Still on the first start of the update.
    Confirming(char),
}

/// Compares the slot before the update with the status after the restart.
pub fn outcome(before: char, after: &Status) -> Outcome {
    if after.running == before {
        Outcome::WentBack(before)
    } else if after.confirming {
        Outcome::Confirming(after.running)
    } else {
        Outcome::Works(after.running)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(name: &str, first: u64) -> Part {
        Part {
            name: name.to_string(),
            type_guid: [1; 16],
            first,
            last: first + 99,
        }
    }

    #[test]
    fn the_update_is_slot_a_of_the_image() {
        let parts = [
            part("muxtra-efi", 2048),
            part("muxtra-root-a", 4096),
            part("muxtra-root-b", 8192),
        ];
        assert_eq!(update_partition(&parts).unwrap().first, 4096);
        assert!(update_partition(&parts[..1]).is_none());
    }

    #[test]
    fn install_command_checks_size_and_digest() {
        let cmd = install_command(4096, &"ab".repeat(32), None);
        assert!(
            cmd.starts_with("gzip -dc | sudo -n muxtra-slot install --size 4096 --sha256 abab")
        );
        assert!(!cmd.contains("--approval"));
        assert!(install_command(1, "ab", Some("QUJD")).ends_with(" --sha256 ab --approval QUJD"));
    }

    #[test]
    fn reads_status() {
        let s = parse_status(
            "Running slot B.\nSlot A: Linux 6.12.118-amd64, works\nSlot B: Linux 6.12.118-amd64, works\n",
        )
        .unwrap();
        assert_eq!(s.running, 'B');
        assert!(!s.confirming);
        assert_eq!(s.slots.len(), 2);

        let s = parse_status(
            "Running slot A, on the first start of an update (not confirmed yet).\nSlot A: Linux 6.12, new update, 2 of 3 tries left\nSlot B: empty\n",
        )
        .unwrap();
        assert_eq!(s.running, 'A');
        assert!(s.confirming);
        assert!(parse_status("bash: muxtra-slot: command not found").is_none());
    }

    #[test]
    fn notices_another_system() {
        assert!(is_other_system(
            "relic.local has a new SSH identity, which is normal after putting Muxtra on it again."
        ));
        assert!(is_other_system("relic.local did not accept your SSH key."));
        assert!(!is_other_system("Could not reach relic.local."));
    }

    #[test]
    fn outcomes() {
        let after = |text: &str| parse_status(text).unwrap();
        assert_eq!(outcome('A', &after("Running slot B.")), Outcome::Works('B'));
        assert_eq!(
            outcome('B', &after("Running slot B.")),
            Outcome::WentBack('B')
        );
        assert_eq!(
            outcome(
                'A',
                &after("Running slot B, on the first start of an update (not confirmed yet).")
            ),
            Outcome::Confirming('B')
        );
        assert_eq!(other('A'), 'B');
        assert_eq!(other('B'), 'A');
    }
}
