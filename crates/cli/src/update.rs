//! `muxtra update`: put a new build on a Mac that already runs Muxtra,
//! over SSH, without touching the drive it runs from.
//!
//! The Mac has two system slots. The update goes into the one that is not
//! running and gets three tries to start. If it never comes up, the Mac
//! goes back to the slot it was on. Home folders are shared by both slots.

use crate::build::{self, clock};
use crate::remote::Mac;
use crate::style::{self, Role, say};
use crate::{Failure, ManifestArgs};
use clap::Args;
use muxtra_build::disk::{self, SECTOR};
use muxtra_build::slots::{self, Outcome};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Args)]
pub struct UpdateArgs {
    #[command(flatten)]
    manifest: ManifestArgs,
    /// Where to reach the Mac, like an IP address (default: <name>.local)
    #[arg(long)]
    host: Option<String>,
    /// Install the update, but let the Mac start it at its next restart
    #[arg(long)]
    no_restart: bool,
    /// Build first without asking, and install QEMU if it is missing
    #[arg(long)]
    yes: bool,
    /// Print the result as JSON, for agents and scripts
    #[arg(long)]
    json: bool,
    /// Send this image instead of building one from muxtra.toml: a
    /// ready-made image (`.img` or `.img.zst`), set up for this Mac at its
    /// first start from the Mac's own settings
    #[arg(long, conflicts_with = "ready_made")]
    image: Option<std::path::PathBuf>,
    /// Send the ready-made image for this version of Muxtra, downloaded
    /// from its release, instead of building one
    #[arg(long)]
    ready_made: bool,
}

/// Prints "t2" on a Mac with Apple's T2 chip (its PCI bridge, 106b:1801 or
/// 106b:1802).
/// Prints "intel" when it could read the PCI devices and none is a T2,
/// nothing when it could not read them.
const T2_PROBE: &str = "n=0; for d in /sys/bus/pci/devices/*; do v=$(cat \"$d/vendor\" 2>/dev/null) || continue; n=$((n + 1)); [ \"$v\" = 0x106b ] && case \"$(cat \"$d/device\")\" in 0x1801|0x1802) echo t2; exit 0 ;; esac; done; [ \"$n\" -gt 0 ] && echo intel; true";

/// How long a restart may take, including three failed tries of a broken
/// update before the Mac goes back.
const RESTART_TIMEOUT: Duration = Duration::from_secs(20 * 60);

pub fn run(args: UpdateArgs) -> Result<(), Failure> {
    if args.json {
        style::send_progress_to_stderr();
    }
    let ready_made = args.image.is_some() || args.ready_made;
    let p = build::prepare_for(&args.manifest.manifest, ready_made)?;
    let name = p.manifest.system.name.clone();
    if !p
        .manifest
        .modules
        .remote
        .contains(&muxtra_manifest::Remote::Ssh)
    {
        return Err(Failure(
            "Updates are sent over SSH, and muxtra.toml has no \"ssh\" in modules.remote. Use `muxtra poof` instead.".to_string(),
        ));
    }
    let o = style::progress();
    let mac = Mac::new(
        args.host.clone(),
        &name,
        &p.manifest.user.name,
        p.identities.clone(),
    );
    let image = if ready_made {
        // Ask the Mac itself whether it has a T2 chip: Muxtra's own list
        // does not know every model, and muxtra.toml may be wrong.
        let seen = mac.run(T2_PROBE, None)?;
        let t2 = match seen.trim() {
            "t2" => true,
            "intel" => false,
            _ => {
                return Err(Failure(format!(
                    "Could not tell whether {name} has a T2 chip, so Muxtra cannot pick its ready-made image. Use `muxtra update` without --ready-made or --image."
                )));
            }
        };
        if muxtra_build::hardware::is_t2(&p.manifest.system.mac) != t2 {
            return Err(Failure(format!(
                "muxtra.toml says {name} is a {}, but it {} a T2 chip. Set mac in muxtra.toml to its model (`cat /sys/class/dmi/id/product_name` on it).",
                p.manifest.system.mac,
                if t2 { "has" } else { "does not have" }
            )));
        }
        let family = muxtra_build::setup::Family::for_model(&p.manifest.system.mac, t2);
        let image = crate::images::pick(args.image.as_deref(), family)?;
        if let Some((_, _, for_family)) = crate::images::placeholder_in(&image)?
            && for_family != family
        {
            return Err(Failure(format!(
                "That ready-made image is for {}, and {name} is one of the {}.",
                for_family.name(),
                family.name()
            )));
        }
        image
    } else {
        if let Some(why) = p.needs_build() {
            say(&o.paint(Role::Dim, why));
            build::build_image(&p, args.yes)?;
            say("");
        }
        p.image()
    };

    // What the Mac runs now.
    let before = mac.run("sudo -n muxtra-slot status 2>&1", None)?;
    let Some(before) = slots::parse_status(&before) else {
        return Err(Failure(format!(
            "{name} runs a Muxtra from before updates existed, or sudo there needs a password. Put Muxtra on it once more with `muxtra poof`; after that, `muxtra update` works."
        )));
    };
    if before.confirming {
        return Err(Failure(format!(
            "{name} is still on the first start of its last update. Wait a minute, then try again."
        )));
    }
    let target = slots::other(before.running);
    // A ready-made image has no user or keys of its own: the Mac's own
    // muxtra-slot hands its settings over, which older ones cannot.
    if crate::images::placeholder_in(&image)?.is_some() {
        let can = mac.run(
            "grep -qx '# muxtra-setup-handoff 2' /usr/sbin/muxtra-slot && echo yes || echo no",
            None,
        )?;
        if can.trim() != "yes" {
            return Err(Failure(format!(
                "{name} runs a Muxtra too old to take a ready-made image (it could not hand its settings over, and nobody could sign in afterwards). Update it once from muxtra.toml with `muxtra update`, then try again."
            )));
        }
    }

    let parts = disk::read_gpt(&read_head(&image)?)?;
    let part = slots::update_partition(&parts)
        .ok_or_else(|| Failure("The image has no system slot. Build it again.".to_string()))?
        .clone();
    say(&format!(
        "{} {} {}",
        o.paint(Role::Accent, "Updating"),
        o.paint(Role::Value, &name),
        o.paint(
            Role::Dim,
            &format!(
                "at {}: slot {} runs now, the update goes into slot {target}.",
                mac.target, before.running
            )
        )
    ));
    let started = Instant::now();
    say(&o.paint(Role::Dim, "  Reading the update..."));
    let sha = hash_part(&image, part.offset(), part.bytes())?;
    say(&o.paint(
        Role::Dim,
        &format!(
            "  Sending {} MB (mostly empty, so much less goes over the network)...",
            part.bytes() / 1_048_576
        ),
    ));
    // A locked kernel takes updates only with your approval, signed here.
    let approval = crate::locks::approve(&mac, &muxtra_build::locks::install_action(&sha), false)?;
    send(
        &mac,
        &image,
        part.offset(),
        part.bytes(),
        &sha,
        approval.as_deref(),
    )?;
    say(&format!(
        "  {} slot {target} is ready.",
        o.paint(Role::Ok, "✓")
    ));

    if args.no_restart {
        let message = format!(
            "{name} starts slot {target} at its next restart. If it does not start, the Mac goes back to slot {} on its own.",
            before.running
        );
        return finish(
            &args,
            &name,
            "installed",
            target,
            before.running,
            &message,
            started,
        );
    }

    say(&o.paint(
        Role::Dim,
        "  Restarting into it. If it does not start, the Mac tries 3 times, then goes back. This can take a few minutes.",
    ));
    let boot_id = mac.run("cat /proc/sys/kernel/random/boot_id", None)?;
    let _ = mac.run("sudo -n systemctl reboot", None);
    let after = wait_for_restart(&mac, boot_id.trim())?;
    match slots::outcome(before.running, &after) {
        Outcome::Works(slot) => {
            let message = format!("{name} runs the update from slot {slot}.");
            finish(
                &args,
                &name,
                "works",
                slot,
                before.running,
                &message,
                started,
            )
        }
        Outcome::WentBack(slot) => {
            let message = format!(
                "The update did not start on {name}, so it went back to slot {slot}, which is running fine. Run `muxtra check` to test the new build in a virtual Mac first."
            );
            if args.json {
                print_json(&name, "went-back", slot, before.running, started);
            }
            Err(Failure(message))
        }
        Outcome::Confirming(slot) => {
            let message = format!(
                "{name} started slot {slot}, but has not confirmed it yet. Check again in a minute with `ssh` and `sudo muxtra-slot status`."
            );
            if args.json {
                print_json(&name, "confirming", slot, before.running, started);
            }
            Err(Failure(message))
        }
    }
}

fn finish(
    args: &UpdateArgs,
    name: &str,
    result: &str,
    slot: char,
    before: char,
    message: &str,
    started: Instant,
) -> Result<(), Failure> {
    if args.json {
        print_json(name, result, slot, before, started);
    } else {
        let o = style::out();
        println!(
            "{} {} {}",
            o.paint(Role::Ok, "✓"),
            message,
            o.paint(Role::Dim, &format!("({})", clock(started.elapsed())))
        );
    }
    Ok(())
}

fn print_json(name: &str, result: &str, slot: char, before: char, started: Instant) {
    let doc = serde_json::json!({
        "ok": result == "works" || result == "installed",
        "name": name,
        "result": result,
        "slot": slot.to_string(),
        "previous_slot": before.to_string(),
        "seconds": started.elapsed().as_secs(),
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&doc).expect("JSON always serializes")
    );
}

fn other_system(mac: &Mac) -> Failure {
    Failure(format!(
        "{} came back running a different system: the Mac started another drive. The update is still waiting in its slot with 3 tries. Restart the Mac holding Option and pick the Muxtra drive.",
        mac.target
    ))
}

fn read_head(image: &Path) -> Result<Vec<u8>, Failure> {
    let mut head = vec![0u8; 34 * SECTOR as usize];
    fs::File::open(image)
        .map_err(|_| {
            Failure(format!(
                "Could not open {}. Build it again.",
                image.display()
            ))
        })?
        .read_exact(&mut head)?;
    Ok(head)
}

/// Reads `len` bytes of the image from `offset` in pieces.
fn each_chunk(
    image: &Path,
    offset: u64,
    len: u64,
    mut f: impl FnMut(&[u8]) -> Result<(), Failure>,
) -> Result<(), Failure> {
    let mut file = fs::File::open(image)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut left = len;
    let mut buf = vec![0u8; 4 << 20];
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..n])?;
        f(&buf[..n])?;
        left -= n as u64;
    }
    Ok(())
}

fn hash_part(image: &Path, offset: u64, len: u64) -> Result<String, Failure> {
    let mut hasher = Sha256::new();
    each_chunk(image, offset, len, |b| {
        hasher.update(b);
        Ok(())
    })?;
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Streams the partition through gzip and SSH into `muxtra-slot install`.
fn send(
    mac: &Mac,
    image: &Path,
    offset: u64,
    len: u64,
    sha: &str,
    approval: Option<&str>,
) -> Result<(), Failure> {
    let mut gzip = Command::new("gzip")
        .args(["-1", "-c"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| Failure("Could not run gzip on this Mac.".to_string()))?;
    let packed = gzip.stdout.take().expect("piped");
    let ssh = Command::new("ssh")
        .args(mac.ssh_args())
        .arg(slots::install_command(len, sha, approval))
        .stdin(Stdio::from(packed))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| Failure("Could not run ssh on this Mac.".to_string()))?;
    let mut input = gzip.stdin.take().expect("piped");
    let image = image.to_path_buf();
    let feeder =
        thread::spawn(move || each_chunk(&image, offset, len, |b| Ok(input.write_all(b)?)));
    let out = ssh.wait_with_output()?;
    let fed = feeder
        .join()
        .unwrap_or_else(|_| Err(Failure(String::new())));
    let _ = gzip.wait();
    let said = String::from_utf8_lossy(&out.stderr);
    if out.status.code() == Some(255) {
        return Err(Failure(mac.problem(&said)));
    }
    if !out.status.success() {
        let reason = said.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("");
        return Err(Failure(format!(
            "The Mac did not take the update. {reason}"
        )));
    }
    fed.map_err(|_| Failure("Reading the image failed partway. Build it again.".to_string()))
}

/// Waits until the Mac is back with a new boot id and has finished
/// deciding about the update, then reads its slot status.
fn wait_for_restart(mac: &Mac, old_boot: &str) -> Result<slots::Status, Failure> {
    let started = Instant::now();
    thread::sleep(Duration::from_secs(10));
    while started.elapsed() < RESTART_TIMEOUT {
        match mac.run("cat /proc/sys/kernel/random/boot_id", None) {
            // Both slots keep the same SSH identity and keys, so a new
            // identity or a refused key means another system answered.
            Err(Failure(why)) if slots::is_other_system(&why) => {
                return Err(other_system(mac));
            }
            Ok(boot) if !boot.trim().is_empty() && boot.trim() != old_boot => {
                if let Ok(text) = mac.run("sudo -n muxtra-slot status 2>&1", None) {
                    match slots::parse_status(&text) {
                        Some(status) if !status.confirming => return Ok(status),
                        Some(_) => {}
                        None => return Err(other_system(mac)),
                    }
                }
            }
            _ => {}
        }
        thread::sleep(Duration::from_secs(5));
    }
    Err(Failure(format!(
        "{} did not come back within {} minutes. If its screen shows an error, write it down. Turning it off and on (up to 3 times) makes it go back to the slot that worked.",
        mac.target,
        RESTART_TIMEOUT.as_secs() / 60
    )))
}
