//! Locked parts (`boot.locked`): the kernel, the bootloader and the SSH
//! settings.
//!
//! On the Mac, `muxtra-slot` keeps them locked: the boot partition is
//! read-only, apt and bootctl refuse to change them, the SSH server's
//! settings and the keys from muxtra.toml are immutable, and a fingerprint
//! shows if anything changed them another way. Unlocking,
//! and updating a locked kernel, need an approval: a signature made here,
//! on the person's own Mac, with one of the SSH keys from muxtra.toml, over
//! a one-time nonce from the Mac. An agent on the Mac does not have the
//! private key, so it cannot approve itself.
//!
//! This module only builds the words and commands. Pure, so it is tested
//! without a Mac.

use muxtra_manifest::Locked;

/// The `ssh-keygen -Y` namespace approvals are signed in.
pub const NAMESPACE: &str = "muxtra";

/// What gets signed: the action and the Mac's one-time nonce.
pub fn approval_message(action: &str, nonce: &str) -> String {
    format!("muxtra {action} {nonce}\n")
}

/// Whether the Mac's answer to `muxtra-slot approve-start` is a nonce. A
/// Mac from before locks existed answers with an error instead.
pub fn is_nonce(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The action for unlocking these parts, in the order given.
pub fn unlock_action(parts: &[Locked]) -> String {
    let ids: Vec<&str> = parts.iter().map(|p| p.id()).collect();
    format!("unlock {}", ids.join(","))
}

/// The action for installing the update with this SHA-256.
pub fn install_action(sha256: &str) -> String {
    format!("install {sha256}")
}

/// The command that unlocks on the Mac, with the approval.
pub fn unlock_command(parts: &[Locked], minutes: u32, approval: &str) -> String {
    let ids: Vec<&str> = parts.iter().map(|p| p.id()).collect();
    format!(
        "sudo -n muxtra-slot unlock {} --minutes {minutes} --approval {approval} 2>&1",
        ids.join(" ")
    )
}

/// The command that locks again (everything when `parts` is empty).
pub fn lock_command(parts: &[Locked]) -> String {
    let ids: Vec<&str> = parts.iter().map(|p| p.id()).collect();
    if ids.is_empty() {
        "sudo -n muxtra-slot lock 2>&1".to_string()
    } else {
        format!("sudo -n muxtra-slot lock {} 2>&1", ids.join(" "))
    }
}

/// Reads "Locked: bootloader kernel." from `muxtra-slot lock`.
pub fn parse_locked(output: &str) -> Option<Vec<String>> {
    output.lines().find_map(|l| {
        let l = l.trim();
        if l.starts_with("Nothing is locked") {
            return Some(Vec::new());
        }
        let rest = l.strip_prefix("Locked: ")?.trim_end_matches('.');
        Some(rest.split_whitespace().map(String::from).collect())
    })
}

/// "the kernel", "the kernel and the bootloader", "the kernel, the
/// bootloader and the SSH settings".
pub fn words(parts: &[Locked]) -> String {
    let names: Vec<String> = parts.iter().map(|p| format!("the {}", p.name())).collect();
    match names.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MUXTRA_SLOT;

    #[test]
    fn approvals_match_what_the_mac_checks() {
        assert_eq!(
            approval_message("unlock kernel,bootloader", "00ff"),
            "muxtra unlock kernel,bootloader 00ff\n"
        );
        // muxtra-slot verifies exactly this message, namespace and identity.
        assert!(MUXTRA_SLOT.contains(r#"printf 'muxtra %s %s\n' "$action" "$nonce""#));
        assert!(MUXTRA_SLOT.contains(&format!("-I muxtra -n {NAMESPACE} ")));
        assert!(MUXTRA_SLOT.contains(r#"verify_approval "install $sha""#));
        assert!(
            MUXTRA_SLOT
                .contains(r#"verify_approval "unlock $(IFS=,; echo "${modules[*]}")" "$approval""#)
        );
        assert_eq!(
            unlock_action(&[Locked::Kernel, Locked::Bootloader]),
            "unlock kernel,bootloader"
        );
        assert_eq!(install_action("ab12"), "install ab12");
    }

    #[test]
    fn nonces() {
        assert!(is_nonce("0123456789abcdef0123456789abcdef"));
        assert!(!is_nonce(""));
        assert!(!is_nonce("Usage: muxtra-slot status | install"));
        assert!(!is_nonce("0123456789abcdef0123456789abcdeg"));
    }

    #[test]
    fn commands() {
        assert_eq!(
            unlock_command(&[Locked::Kernel], 60, "QUJD"),
            "sudo -n muxtra-slot unlock kernel --minutes 60 --approval QUJD 2>&1"
        );
        assert_eq!(lock_command(&[]), "sudo -n muxtra-slot lock 2>&1");
        assert_eq!(
            lock_command(&[Locked::Bootloader]),
            "sudo -n muxtra-slot lock bootloader 2>&1"
        );
    }

    #[test]
    fn lock_output() {
        assert_eq!(
            parse_locked("Locked: bootloader kernel.\n"),
            Some(vec!["bootloader".to_string(), "kernel".to_string()])
        );
        assert_eq!(
            parse_locked("Nothing is locked in muxtra.toml.\n"),
            Some(vec![])
        );
        assert_eq!(parse_locked("sudo: a password is required\n"), None);
        assert_eq!(
            words(&[Locked::Kernel, Locked::Bootloader]),
            "the kernel and the bootloader"
        );
        assert_eq!(
            words(&[Locked::Kernel, Locked::Bootloader, Locked::Ssh]),
            "the kernel, the bootloader and the SSH settings"
        );
        assert_eq!(
            parse_locked("Locked: bootloader kernel ssh.\n"),
            Some(vec!["bootloader".into(), "kernel".into(), "ssh".into()])
        );
    }
}
