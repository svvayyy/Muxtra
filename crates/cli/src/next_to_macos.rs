//! `muxtra poof --next-to-macos` and `--whole-drive`: puts Muxtra on a Mac's
//! own drive, next to macOS. Run on that Mac itself, it installs a
//! ready-made image (downloaded for this version of Muxtra, nothing to
//! build); with `--host`, it reaches another Mac over SSH and sends a build
//! (or, with `--ready-made` or `--image`, a ready-made image).
//! The work on the Mac is done by next-to-macos.sh (see the build crate).

use crate::build::{self, clock};
use crate::style::{self, Role, say};
use crate::{Failure, images, prompt};
use muxtra_build::disk::{self, Part, SECTOR};
use muxtra_build::next_to_macos as ntm;
use muxtra_build::setup::{self, Family};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Instant;

pub struct Options<'a> {
    /// Another Mac to reach over SSH. None: this Mac.
    pub host: Option<&'a str>,
    pub size: Option<&'a str>,
    pub yes: bool,
    pub no_ssh_config: bool,
    /// The person says Secure Boot is off (needed on T2 Macs).
    pub secure_boot_off: bool,
    /// Muxtra's first start erases macOS and takes the whole drive.
    pub whole_drive: bool,
    /// An image to install instead of building one: ready-made (`.img` or
    /// `.img.zst`) or built with `muxtra build`.
    pub image: Option<&'a Path>,
    /// Install the ready-made image for this version (downloaded).
    pub ready_made: bool,
}

/// The ssh options for a Mac running macOS. The person's own SSH setup
/// (keys, ~/.ssh/config) decides how to sign in.
fn ssh(host: &str) -> Command {
    let mut c = Command::new("ssh");
    c.args([
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=10",
        "-o",
        "ServerAliveInterval=15",
        "-C",
        host,
    ]);
    c
}

/// A shell command on the Mac: over SSH, or here.
fn on_mac(host: Option<&str>, script: &str) -> Command {
    match host {
        Some(host) => {
            let mut c = ssh(host);
            c.arg(script);
            c
        }
        None => {
            let mut c = Command::new("/bin/bash");
            c.arg("-c").arg(script);
            c
        }
    }
}

/// The image to install, and what a ready-made one needs.
struct Payload {
    image: PathBuf,
    /// For a ready-made image: where the settings go inside the boot
    /// partition, and the bytes.
    settings: Option<(u64, Vec<u8>)>,
    kernel_args: Vec<String>,
    /// Apple's Wi-Fi firmware from the Mac's own macOS (T2 Macs).
    firmware: Option<Vec<u8>>,
}

pub fn run(manifest: &Path, opts: Options) -> Result<(), Failure> {
    let local = opts.host.is_none();
    if local && !cfg!(target_os = "macos") {
        return Err(Failure(
            "Run this on the Intel Mac you are putting Muxtra on, while it runs macOS. To reach another Mac over the network, add --host.".to_string(),
        ));
    }
    let interactive = prompt::someone_is_here();
    // On the Mac itself with no muxtra.toml yet: make one, as `muxtra new`
    // would.
    let toml = crate::files::manifest_path(manifest);
    if local && !toml.is_file() {
        let o = style::progress();
        say(&o.rich(
            Role::Dim,
            "There is no muxtra.toml here yet, so Muxtra makes one for this Mac first (like `muxtra new`).",
        ));
        crate::new::run(crate::new::NewArgs::here(
            crate::files::folder_of(&toml),
            opts.yes,
        ))?;
        say("");
    }
    // Anything but a build over SSH installs a ready-made image (or a
    // given one), so nothing needs building beforehand.
    let ready_made = local || opts.image.is_some() || opts.ready_made;
    let p = build::prepare_for(manifest, ready_made)?;
    let o = style::progress();
    let bytes = match opts.size {
        Some(s) => ntm::parse_size(s)?,
        None if opts.whole_drive => ntm::WHOLE_DRIVE_BYTES,
        None => ntm::DEFAULT_BYTES,
    };
    let label = opts.host.unwrap_or("This Mac");
    let model = p.manifest.system.mac.clone();

    // Ask the Mac first, so nobody waits for a build or a download only to
    // hear it is wrong.
    let facts = on_mac(opts.host, ntm::PRECHECK)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|_| Failure("Could not run ssh on this Mac.".to_string()))?;
    if !facts.status.success() {
        return Err(Failure(match opts.host {
            Some(host) => format!(
                "Could not reach {host} over SSH. Turn on Remote Login on that Mac (System Settings, General, Sharing), check that `ssh {host}` works from here, then try again."
            ),
            None => "Could not look at this Mac's drive.".to_string(),
        }));
    }
    let facts = ntm::MacFacts::parse(&String::from_utf8_lossy(&facts.stdout));
    let notes = ntm::review(
        label,
        &facts,
        &model,
        muxtra_build::hardware::is_t2(&model),
        bytes,
        opts.secure_boot_off,
    )
    .map_err(Failure)?;
    let macos = facts.macos.clone();
    let needs_password = facts.sudo_needs_password;
    for note in &notes {
        say(&o.paint(Role::Dim, note));
    }
    // On the Mac itself, its own key only works from macOS. The computers
    // this Mac already lets in (~/.ssh/authorized_keys) may sign in too, if
    // the person says so. They are never approvers for unlocks or updates.
    let login_keys = if local {
        authorized_keys(&p, interactive && !opts.yes)?
    } else {
        Vec::new()
    };

    if opts.whole_drive {
        say(&o.paint(Role::Accent, &ntm::erase_summary(label, &facts)));
        if !opts.yes {
            if !interactive {
                return Err(Failure(
                    "Giving Muxtra the whole drive erases macOS and everything on it. Confirm with --yes.".to_string(),
                ));
            }
            let word = opts.host.unwrap_or("erase");
            let answer = prompt::ask(&format!("To erase it, type {word}"), None)?;
            if answer.trim() != word {
                return Err(Failure("Nothing changed.".to_string()));
            }
        }
    } else if !opts.yes {
        if !interactive {
            return Err(Failure(
                "Putting Muxtra next to macOS shrinks macOS's part of the drive. Confirm with --yes.".to_string(),
            ));
        }
        say(&format!(
            "{} gives {} GB of its drive to Muxtra. macOS (version {macos}) keeps its files and still starts.",
            o.paint(Role::Value, label),
            bytes / 1_000_000_000
        ));
        let answer = prompt::ask("Go ahead? (y/N)", Some("N"))?;
        if !answer.eq_ignore_ascii_case("y") && !answer.eq_ignore_ascii_case("yes") {
            return Err(Failure("Nothing changed.".to_string()));
        }
    }
    let password = if needs_password {
        if !interactive {
            return Err(Failure(match opts.host {
                Some(host) => format!(
                    "sudo on {host} needs a password, and no one is at the keyboard to type it. Run this in a terminal."
                ),
                None => "Changing this Mac's drive needs an administrator's password, and no one is at the keyboard to type it. Run this in a terminal.".to_string(),
            }));
        }
        let whose = match opts.host {
            Some(host) => format!("your account on {host}"),
            None => "your account on this Mac (it must be an administrator)".to_string(),
        };
        say(&o.paint(
            Role::Dim,
            "Changing the drive needs administrator rights (sudo), so Muxtra asks for the password once.",
        ));
        Some(rpassword::prompt_password(format!(
            "Password for {whose} (it will not show): "
        ))?)
    } else {
        None
    };

    let payload = payload(&p, &opts, &facts, login_keys)?;
    let parts = disk::read_gpt(&read_head(&payload.image)?)?;
    let part = |name: &str| -> Result<Part, Failure> {
        parts
            .iter()
            .find(|p| p.name == name)
            .cloned()
            .ok_or_else(|| {
                Failure(format!(
                    "The image has no {name} partition. Build it again."
                ))
            })
    };
    let (root, home, esp) = (
        part("muxtra-root-a")?,
        part("muxtra-home")?,
        part("muxtra-efi")?,
    );

    say(&format!(
        "{} {} {}",
        o.paint(Role::Accent, "Putting Muxtra on"),
        o.paint(Role::Value, label),
        o.paint(
            Role::Dim,
            if local {
                "next to macOS."
            } else {
                "next to macOS, over the network."
            }
        )
    ));
    let started = Instant::now();
    let mut child = on_mac(
        opts.host,
        &ntm::remote_command(
            &model,
            bytes,
            root.bytes() / ntm::MAX_SECTOR * ntm::MAX_SECTOR,
            home.bytes() / ntm::MAX_SECTOR * ntm::MAX_SECTOR,
            password.is_some(),
            opts.whole_drive,
            &payload.kernel_args,
        ),
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .map_err(|_| Failure("Could not start the install.".to_string()))?;
    let mut input = child.stdin.take().expect("piped");
    let image_path = payload.image.clone();
    let settings = payload.settings.clone();
    let firmware = payload.firmware.clone();
    let feeder = thread::spawn(move || -> Result<(), Failure> {
        if let Some(pw) = password {
            input.write_all(format!("{pw}\n").as_bytes())?;
        }
        send_part(&mut input, &image_path, "root", &root, None)?;
        send_part(&mut input, &image_path, "home", &home, None)?;
        let patch = settings.as_ref().map(|(at, bytes)| (*at, bytes.as_slice()));
        send_part(&mut input, &image_path, "esp", &esp, patch)?;
        if let Some(fw) = &firmware {
            send_bytes(&mut input, "firmware", fw)?;
        }
        input.write_all(ntm::STREAM_END.as_bytes())?;
        Ok(())
    });
    let mut stderr = child.stderr.take().expect("piped");
    let errors = thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let mut esp_id = None;
    let mut error = None;
    for line in BufReader::new(child.stdout.take().expect("piped")).lines() {
        let line = line?;
        if let Some(rest) = line.strip_prefix("MUXTRA-STEP ") {
            let text = rest.split_once(' ').map_or(rest, |(_, t)| t);
            say(&format!(
                "  {} {}",
                o.paint(Role::Dim, &clock(started.elapsed())),
                text
            ));
        } else if let Some(why) = line.strip_prefix("MUXTRA-ERROR ") {
            error = Some(why.to_string());
        } else if let Some(id) = line.strip_prefix("MUXTRA-DONE ") {
            esp_id = Some(id.to_string());
        }
    }
    let status = child.wait()?;
    let fed = feeder
        .join()
        .unwrap_or_else(|_| Err(Failure(String::new())));
    let said = errors.join().unwrap_or_default();
    if !status.success() || esp_id.is_none() {
        let reason = said
            .lines()
            .rfind(|l| !l.trim().is_empty() && !l.contains("Password"))
            .unwrap_or("The Mac stopped partway.");
        if let Some(why) = error {
            return Err(Failure(why));
        }
        if said.contains("incorrect password") || said.contains("Sorry, try again") {
            return Err(Failure(
                "That password did not work. Nothing changed.".to_string(),
            ));
        }
        return Err(Failure(reason.trim().to_string()));
    }
    fed?;

    let name = &p.manifest.system.name;
    let ssh_on = p
        .manifest
        .modules
        .remote
        .contains(&muxtra_manifest::Remote::Ssh);
    // ~/.ssh/config on this Mac only helps when it is another Mac.
    if !local && !opts.no_ssh_config && ssh_on {
        crate::poof::add_ssh_host(name, &p.manifest.user.name, &p.identities)?;
    }
    let out = style::out();
    let (on, restart) = match opts.host {
        Some(host) => (host.to_string(), format!("Restart {host}")),
        None => ("this Mac".to_string(), "Restart this Mac".to_string()),
    };
    println!(
        "{} Muxtra is on {on}, next to macOS. {}",
        out.paint(Role::Ok, "✓"),
        out.paint(Role::Dim, &format!("({})", clock(started.elapsed())))
    );
    if opts.whole_drive {
        println!(
            "Nothing is erased yet. {restart} holding the Option key and pick {}, the one with a plain gray drive. That first start makes Muxtra the startup disk, erases macOS and everything else on the drive, and restarts once by itself; after that, Muxtra has the whole drive.",
            out.paint(Role::Value, "\"EFI Boot\"")
        );
        println!(
            "To keep macOS after all, do not start Muxtra: remove its partitions in Disk Utility instead."
        );
    } else {
        println!(
            "{restart} holding the Option key and pick {}, the one with a plain gray drive. macOS does not let anything choose the startup disk for it, so this one start needs the keyboard. After that, Muxtra is the startup disk.",
            out.paint(Role::Value, "\"EFI Boot\"")
        );
        println!(
            "To start macOS, hold Option at startup. To make macOS the startup disk again, run `sudo muxtra-slot startup-disk before` on Muxtra."
        );
    }
    if payload.settings.is_some() {
        println!(
            "{}",
            out.rich(
                Role::Dim,
                "Its first start sets it up from your settings (name, user, keys, Wi-Fi), then wipes them from the boot partition. Drivers and coding agents finish in the background; `muxtra check --real` shows when."
            )
        );
    }
    if local && ssh_on {
        println!(
            "{}",
            out.rich(
                Role::Dim,
                &format!(
                    "From another computer with one of its keys, reach it with `ssh {}@{name}.local`.",
                    p.manifest.user.name
                )
            )
        );
    }
    Ok(())
}

/// The keys in this Mac's ~/.ssh/authorized_keys (the computers that can
/// already sign in to it) that muxtra.toml does not have, if the person
/// wants them to sign in to Muxtra too. With no one to ask, none.
fn authorized_keys(p: &build::Prepared, ask: bool) -> Result<Vec<String>, Failure> {
    let Some(home) = std::env::var_os("HOME") else {
        return Ok(Vec::new());
    };
    let path = PathBuf::from(home).join(".ssh/authorized_keys");
    let Ok(text) = fs::read_to_string(&path) else {
        return Ok(Vec::new());
    };
    let mut keys: Vec<String> = Vec::new();
    for line in text.lines().map(str::trim) {
        // Plain keys only: lines with options (command=, from=) are left out.
        let ok = ["ssh-", "ecdsa-", "sk-"]
            .iter()
            .any(|k| line.starts_with(k))
            && !line.chars().any(|c| c.is_control());
        if ok && !p.inputs.ssh_keys.iter().any(|k| k == line) && !keys.iter().any(|k| k == line) {
            keys.push(line.to_string());
        }
    }
    if keys.is_empty() {
        return Ok(keys);
    }
    let o = style::progress();
    let n = keys.len();
    let these = if n == 1 { "this key" } else { "these keys" };
    if !ask {
        say(&o.rich(
            Role::Dim,
            &format!(
                "This Mac lets in {n} more SSH key{} (~/.ssh/authorized_keys). They are not added to Muxtra; add them to ssh_keys in muxtra.toml to keep them.",
                if n == 1 { "" } else { "s" }
            ),
        ));
        return Ok(Vec::new());
    }
    say(&o.paint(
        Role::Dim,
        &format!(
            "This Mac lets in {n} more SSH key{} (~/.ssh/authorized_keys):",
            if n == 1 { "" } else { "s" }
        ),
    ));
    for key in &keys {
        let comment = key.split_whitespace().nth(2).unwrap_or("(no name)");
        say(&format!("  {}", o.paint(Role::Value, comment)));
    }
    let answer = prompt::ask(
        &format!("Let {these} sign in to Muxtra too? They cannot approve unlocks. (Y/n)"),
        Some("Y"),
    )?;
    Ok(
        if answer.eq_ignore_ascii_case("n") || answer.eq_ignore_ascii_case("no") {
            Vec::new()
        } else {
            keys
        },
    )
}

/// Works out what to install: a build from muxtra.toml (over SSH only),
/// or a ready-made image with the settings written into it.
fn payload(
    p: &build::Prepared,
    opts: &Options,
    facts: &ntm::MacFacts,
    login_keys: Vec<String>,
) -> Result<Payload, Failure> {
    let o = style::progress();
    let local = opts.host.is_none();
    if !local && opts.image.is_none() && !opts.ready_made {
        if let Some(why) = p.needs_build() {
            say(&o.paint(Role::Dim, why));
            build::build_image(p, opts.yes)?;
            say("");
        }
        return Ok(Payload {
            image: p.image(),
            settings: None,
            kernel_args: Vec::new(),
            firmware: None,
        });
    }
    let family = Family::for_model(&p.manifest.system.mac, facts.t2);
    let (image, at, settings) = match opts.image {
        // The download: the settings first, so a muxtra.toml the ready-made
        // image cannot follow is said before anything is downloaded.
        None => {
            let settings = images::settings_for(p, family)?;
            let image = images::ready_made(family)?;
            let (_, at, for_family) = images::placeholder_in(&image)?.ok_or_else(|| {
                Failure("The downloaded image has no place for settings, so it was not used. Delete it from Muxtra's cache folder and try again.".to_string())
            })?;
            if for_family != family {
                return Err(wrong_family(for_family, family));
            }
            (image, at, settings)
        }
        Some(path) => {
            let image = images::pick(Some(path), family)?;
            match images::placeholder_in(&image)? {
                Some((_, at, for_family)) => {
                    if for_family != family {
                        return Err(wrong_family(for_family, family));
                    }
                    (image, at, images::settings_for(p, family)?)
                }
                None => {
                    // An image built for this Mac with `muxtra build`: it
                    // has everything in it already.
                    say(&o.paint(
                        Role::Dim,
                        "That image has no place for settings, so it goes on as it is: it must have been built for this Mac with `muxtra build`.",
                    ));
                    return Ok(Payload {
                        image,
                        settings: None,
                        kernel_args: Vec::new(),
                        firmware: None,
                    });
                }
            }
        }
    };
    let mut settings = settings;
    settings.login_keys = login_keys;
    let firmware = if family == Family::T2 && settings.wifi_on {
        let fw = crate::firmware::packed_from(opts.host)?;
        if fw.is_none() {
            return Err(Failure(format!(
                "Wi-Fi on this Mac needs Apple's firmware from its macOS, and {} has none for a T2 chip in /usr/share/firmware/wifi.",
                opts.host.unwrap_or("this Mac")
            )));
        }
        fw
    } else {
        None
    };
    let text = setup::render(&settings);
    Ok(Payload {
        image,
        settings: Some((at, setup::fill(&text).map_err(Failure)?)),
        kernel_args: settings.kernel_args.clone(),
        firmware,
    })
}

fn wrong_family(image: Family, mac: Family) -> Failure {
    Failure(format!(
        "That ready-made image is for {}, and this Mac is one of the {}.",
        image.name(),
        mac.name()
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

/// Sends one partition of the image: only the parts that hold data. With
/// `patch` (offset inside the partition, bytes), those bytes are sent in
/// place of the image's (the settings of a ready-made image).
fn send_part(
    out: &mut impl Write,
    image: &Path,
    name: &str,
    part: &Part,
    patch: Option<(u64, &[u8])>,
) -> Result<(), Failure> {
    let file = fs::File::open(image)?;
    let base = part.offset();
    let size = part.bytes();
    let mut raw = Vec::new();
    let mut pos = 0;
    while pos < size {
        let (start, end) = crate::poof::next_data(&file, base + pos, base + size);
        if start >= base + size {
            break;
        }
        raw.push((start - base, end - base));
        pos = end - base;
    }
    if let Some((at, bytes)) = patch {
        raw.push((at, at + bytes.len() as u64));
        raw.sort_unstable();
    }
    let (extents, usable) = ntm::plan_extents(&raw, size);
    out.write_all(ntm::part_header(name, usable).as_bytes())?;
    let mut sha = Sha256::new();
    let mut f = &file;
    let mut buf = vec![0u8; 8 << 20];
    for (off, len) in extents {
        out.write_all(ntm::data_header(off, len).as_bytes())?;
        f.seek(SeekFrom::Start(base + off))?;
        let mut left = len;
        let mut at = off;
        while left > 0 {
            let n = left.min(buf.len() as u64) as usize;
            f.read_exact(&mut buf[..n])?;
            if let Some((p_at, bytes)) = patch {
                overlay(&mut buf[..n], at, p_at, bytes);
            }
            sha.update(&buf[..n]);
            out.write_all(&buf[..n])?;
            left -= n as u64;
            at += n as u64;
        }
    }
    let hex: String = sha.finalize().iter().map(|b| format!("{b:02x}")).collect();
    out.write_all(ntm::part_end(&hex).as_bytes())?;
    Ok(())
}

/// Copies the part of `bytes` (which belong at `p_at`) that falls in
/// `buf` (which holds what is at `at`).
fn overlay(buf: &mut [u8], at: u64, p_at: u64, bytes: &[u8]) {
    let start = at.max(p_at);
    let end = (at + buf.len() as u64).min(p_at + bytes.len() as u64);
    if start < end {
        buf[(start - at) as usize..(end - at) as usize]
            .copy_from_slice(&bytes[(start - p_at) as usize..(end - p_at) as usize]);
    }
}

/// Sends a small file (like Apple's firmware) as one part.
fn send_bytes(out: &mut impl Write, name: &str, bytes: &[u8]) -> Result<(), Failure> {
    out.write_all(ntm::part_header(name, bytes.len() as u64).as_bytes())?;
    out.write_all(ntm::data_header(0, bytes.len() as u64).as_bytes())?;
    out.write_all(bytes)?;
    let hex: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    out.write_all(ntm::part_end(&hex).as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Perl receiver from next-to-macos.sh, as it runs on the Mac.
    fn receiver() -> String {
        let s = ntm::SCRIPT;
        let start = s.find("/usr/bin/perl -e '").expect("perl start") + "/usr/bin/perl -e '".len();
        let end = start + s[start..].find("\n' || die").expect("perl end");
        s[start..end].to_string()
    }

    #[test]
    fn the_mac_gets_exactly_what_the_image_holds() {
        let dir = std::env::temp_dir().join(format!("muxtra-ntm-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // An "image" with three partitions holding data at scattered places.
        let mib = 1024 * 1024;
        let image = dir.join("image.img");
        let f = fs::File::create(&image).unwrap();
        f.set_len(40 * mib).unwrap();
        let mut f = f;
        let parts = [
            Part {
                name: "muxtra-root-a".into(),
                type_guid: [1; 16],
                first: 2048,
                last: 2048 + 16384 - 1,
            },
            Part {
                name: "muxtra-home".into(),
                type_guid: [2; 16],
                first: 20480,
                last: 20480 + 12345 - 1,
            },
            Part {
                name: "muxtra-efi".into(),
                type_guid: [3; 16],
                first: 40960,
                last: 40960 + 8192 - 1,
            },
        ];
        for (i, p) in parts.iter().enumerate() {
            for (at, len) in [(0u64, 4096u64), (3 * mib + 7, 100), (p.bytes() - 600, 600)] {
                f.seek(SeekFrom::Start(p.offset() + at)).unwrap();
                f.write_all(&vec![b'a' + i as u8 + (at % 7) as u8; len as usize])
                    .unwrap();
            }
        }
        drop(f);
        let mut stream = Vec::new();
        for (name, p) in ["root", "home", "esp"].iter().zip(&parts) {
            send_part(&mut stream, &image, name, p, None).unwrap();
        }
        stream.extend_from_slice(ntm::STREAM_END.as_bytes());

        let targets: Vec<_> = ["root", "home", "esp"]
            .iter()
            .map(|n| dir.join(n))
            .collect();
        // Raw partitions already exist at their full size.
        for (t, p) in targets[..2].iter().zip(&parts) {
            fs::File::create(t)
                .unwrap()
                .set_len(p.bytes() + mib)
                .unwrap();
        }
        let mut child = Command::new("perl")
            .arg("-e")
            .arg(receiver())
            .env("MUXTRA_ROOT", &targets[0])
            .env("MUXTRA_HOME", &targets[1])
            .env("MUXTRA_ESP", &targets[2])
            .env("MUXTRA_BLOCK", "4096")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("perl");
        child.stdin.take().unwrap().write_all(&stream).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "MUXTRA-PART root ok\nMUXTRA-PART home ok\nMUXTRA-PART esp ok\n"
        );
        let all = fs::read(&image).unwrap();
        for (t, p) in targets.iter().zip(&parts) {
            let got = fs::read(t).unwrap();
            let usable = (p.bytes() / ntm::MAX_SECTOR * ntm::MAX_SECTOR) as usize;
            let want = &all[p.offset() as usize..p.offset() as usize + usable];
            assert_eq!(&got[..usable], want, "{}", p.name);
        }

        // A ready-made image: the settings go in place of the placeholder,
        // and Apple's firmware comes along as a file.
        let patch = (3 * mib + 4096, vec![b'S'; 70_000]);
        let mut stream = Vec::new();
        send_part(
            &mut stream,
            &image,
            "esp",
            &parts[2],
            Some((patch.0, patch.1.as_slice())),
        )
        .unwrap();
        send_bytes(&mut stream, "firmware", b"apple firmware").unwrap();
        stream.extend_from_slice(ntm::STREAM_END.as_bytes());
        let fw = dir.join("firmware.tar");
        let mut child = Command::new("perl")
            .arg("-e")
            .arg(receiver())
            .env("MUXTRA_ESP", &targets[2])
            .env("MUXTRA_FIRMWARE", &fw)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&stream).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        assert_eq!(fs::read(&fw).unwrap(), b"apple firmware");
        let got = fs::read(&targets[2]).unwrap();
        let (at, len) = (patch.0 as usize, patch.1.len());
        assert_eq!(&got[at..at + len], &patch.1[..]);
        let want = &all[parts[2].offset() as usize..];
        assert_eq!(&got[..at], &want[..at]);
        assert_eq!(
            &got[at + len..at + len + 100],
            &want[at + len..at + len + 100]
        );

        // A stream cut off partway is refused.
        let mut child = Command::new("perl")
            .arg("-e")
            .arg(receiver())
            .env("MUXTRA_ROOT", &targets[0])
            .env("MUXTRA_HOME", &targets[1])
            .env("MUXTRA_ESP", &targets[2])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Perl may stop reading as soon as it sees the stream is short.
        let _ = child
            .stdin
            .take()
            .unwrap()
            .write_all(&stream[..stream.len() / 3]);
        let out = child.wait_with_output().unwrap();
        assert!(!out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("ended in the middle"),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
