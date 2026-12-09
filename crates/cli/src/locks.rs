//! `muxtra unlock` and `muxtra lock`: the kernel, bootloader and SSH
//! settings on a Mac running Muxtra are locked (`boot.locked`). Unlocking takes a yes from
//! you, and an approval signed here with your SSH key, so an agent on the
//! Mac cannot unlock them itself. They lock again with `muxtra lock`, at
//! the next restart, or when the time runs out.

use crate::remote::Mac;
use crate::style::{self, Role, say};
use crate::{Failure, ManifestArgs, files, keys, prompt};
use clap::{Args, ValueEnum};
use muxtra_build::locks;
use muxtra_manifest::{Locked, Manifest, Remote};
use std::io::Write;
use std::process::{Command, Stdio};

/// A part that can be locked.
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Part {
    Kernel,
    Bootloader,
    /// The SSH server's settings and the keys from muxtra.toml
    Ssh,
}

impl Part {
    fn locked(self) -> Locked {
        match self {
            Part::Kernel => Locked::Kernel,
            Part::Bootloader => Locked::Bootloader,
            Part::Ssh => Locked::Ssh,
        }
    }
}

#[derive(Args)]
pub struct UnlockArgs {
    #[command(flatten)]
    manifest: ManifestArgs,
    /// What to unlock: kernel, bootloader, ssh, or more than one
    #[arg(required = true, value_enum)]
    parts: Vec<Part>,
    /// Where to reach the Mac, like an IP address (default: <name>.local)
    #[arg(long)]
    host: Option<String>,
    /// Minutes until it locks again on its own (a restart locks it too)
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u32).range(1..=1440))]
    minutes: u32,
    /// Unlock without asking, when you have already decided
    #[arg(long)]
    yes: bool,
    /// Print the result as JSON, for agents and scripts
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
pub struct LockArgs {
    #[command(flatten)]
    manifest: ManifestArgs,
    /// What to lock again (default: everything muxtra.toml locks)
    #[arg(value_enum)]
    parts: Vec<Part>,
    /// Where to reach the Mac, like an IP address (default: <name>.local)
    #[arg(long)]
    host: Option<String>,
    /// Print the result as JSON, for agents and scripts
    #[arg(long)]
    json: bool,
}

/// The Mac from muxtra.toml, reached over SSH with its keys.
fn connect(manifest: &ManifestArgs, host: Option<String>) -> Result<(Manifest, Mac), Failure> {
    let (path, manifest) = files::load_manifest(&manifest.manifest)?;
    if !manifest.modules.remote.contains(&Remote::Ssh) {
        return Err(Failure(
            "Locks are changed over SSH, and muxtra.toml has no \"ssh\" in modules.remote."
                .to_string(),
        ));
    }
    let dir = files::folder_of(&path);
    let mac = Mac::new(
        host,
        &manifest.system.name,
        &manifest.user.name,
        keys::resolve(&manifest.user.ssh_keys, &dir)?.identities,
    );
    Ok((manifest, mac))
}

/// Signs `message` with an SSH key, the way the Mac checks it.
fn sign(identity: &std::path::Path, message: &str) -> Option<Vec<u8>> {
    let mut child = Command::new("ssh-keygen")
        .args(["-Y", "sign", "-q", "-n", locks::NAMESPACE, "-f"])
        .arg(identity)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(message.as_bytes()).ok()?;
    let out = child.wait_with_output().ok()?;
    (out.status.success() && !out.stdout.is_empty()).then_some(out.stdout)
}

/// Gets a one-time nonce from the Mac and signs `action` with it. None
/// when the Mac runs a Muxtra from before locks, or (unless `required`)
/// when no key here can sign.
pub fn approve(mac: &Mac, action: &str, required: bool) -> Result<Option<String>, Failure> {
    let answer = mac.run("sudo -n muxtra-slot approve-start 2>/dev/null", None)?;
    let nonce = answer.trim();
    if !locks::is_nonce(nonce) {
        return Ok(None);
    }
    let message = locks::approval_message(action, nonce);
    for id in &mac.identities {
        if let Some(sig) = sign(id, &message) {
            return Ok(Some(muxtra_build::base64(&sig)));
        }
    }
    if required {
        Err(Failure(
            "Approving needs the private half of one of the SSH keys in muxtra.toml, on this Mac. None of them could sign here.".to_string(),
        ))
    } else {
        Ok(None)
    }
}

/// "the SSH settings" -> "The SSH settings are", "the kernel" -> "The kernel is".
fn capitalized(words: &str) -> String {
    let verb = if words.ends_with('s') { "are" } else { "is" };
    let mut c = words.chars();
    match c.next() {
        Some(first) => format!("{}{} {verb}", first.to_uppercase(), c.as_str()),
        None => String::new(),
    }
}

fn old_system(name: &str) -> Failure {
    Failure(format!(
        "{name} runs a Muxtra from before locks existed, so nothing there is locked yet. `muxtra update` brings them."
    ))
}

/// The last thing the Mac said, for an error.
fn last_line(text: &str) -> &str {
    text.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("")
}

pub fn run_unlock(args: UnlockArgs) -> Result<(), Failure> {
    if args.json {
        style::send_progress_to_stderr();
    }
    let (manifest, mac) = connect(&args.manifest, args.host.clone())?;
    let name = manifest.system.name.clone();
    let mut parts: Vec<Locked> = Vec::new();
    for p in &args.parts {
        let l = p.locked();
        if !manifest.boot.locked.contains(&l) {
            return Err(Failure(format!(
                "{} not locked in muxtra.toml, so there is nothing to unlock.",
                capitalized(&locks::words(&[l]))
            )));
        }
        if !parts.contains(&l) {
            parts.push(l);
        }
    }
    let what = locks::words(&parts);
    let o = style::progress();
    say(&o.paint(
        Role::Dim,
        &format!(
            "Unlocking {what} on {name} lets anything there with sudo, AI agents included, change it, until you run `muxtra lock`, the Mac restarts, or {} minutes pass. {}",
            args.minutes,
            if parts.iter().all(|p| *p == Locked::Ssh) {
                "If they are changed into something that does not work, you may not get back in over SSH, except at the Mac itself."
            } else {
                "If it is changed into something that does not work, the Mac may not start, and going back to the other slot only covers updates."
            }
        ),
    ));
    if !args.yes {
        if !prompt::someone_is_here() || args.json {
            return Err(Failure(
                "Nothing was unlocked: unlocking needs a yes from you. Run it in a terminal, or add --yes once you have decided.".to_string(),
            ));
        }
        let answer = prompt::ask("Unlock it? (y/N)", Some("N"))?;
        if !answer.eq_ignore_ascii_case("y") && !answer.eq_ignore_ascii_case("yes") {
            return Err(Failure("Nothing was unlocked.".to_string()));
        }
    }
    let approval =
        approve(&mac, &locks::unlock_action(&parts), true)?.ok_or_else(|| old_system(&name))?;
    let said = mac.run(
        &locks::unlock_command(&parts, args.minutes, &approval),
        None,
    )?;
    if !said.lines().any(|l| l.starts_with("Unlocked: ")) {
        return Err(Failure(format!(
            "{name} did not unlock. {}",
            last_line(&said)
        )));
    }
    if args.json {
        let ids: Vec<&str> = parts.iter().map(|p| p.id()).collect();
        let doc = serde_json::json!({
            "ok": true,
            "name": name,
            "unlocked": ids,
            "minutes": args.minutes,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&doc).expect("JSON always serializes")
        );
    } else {
        let out = style::out();
        println!(
            "{} Unlocked {what} on {name} for {} minutes. `muxtra lock` locks it again sooner, and so does a restart.",
            out.paint(Role::Ok, "✓"),
            args.minutes
        );
    }
    Ok(())
}

pub fn run_lock(args: LockArgs) -> Result<(), Failure> {
    if args.json {
        style::send_progress_to_stderr();
    }
    let (manifest, mac) = connect(&args.manifest, args.host.clone())?;
    let name = manifest.system.name.clone();
    let mut parts: Vec<Locked> = Vec::new();
    for p in &args.parts {
        if !parts.contains(&p.locked()) {
            parts.push(p.locked());
        }
    }
    let said = mac.run(&locks::lock_command(&parts), None)?;
    if said.contains("Usage: muxtra-slot") {
        return Err(old_system(&name));
    }
    let Some(now) = locks::parse_locked(&said) else {
        return Err(Failure(format!(
            "{name} did not lock. {}",
            last_line(&said)
        )));
    };
    if args.json {
        let doc = serde_json::json!({ "ok": true, "name": name, "locked": now });
        println!(
            "{}",
            serde_json::to_string_pretty(&doc).expect("JSON always serializes")
        );
    } else {
        let out = style::out();
        let message = if now.is_empty() {
            format!("Nothing is locked on {name} (muxtra.toml locks nothing).")
        } else {
            format!(
                "Locked on {name}: {}.",
                now.iter()
                    .map(|id| if id == "ssh" {
                        "SSH settings"
                    } else {
                        id.as_str()
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        println!("{} {message}", out.paint(Role::Ok, "✓"));
    }
    Ok(())
}
