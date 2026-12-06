//! `muxtra poof --host <mac> --next-to-macos`: puts Muxtra on a Mac's own
//! drive, next to macOS, over SSH. macOS keeps its files and still starts.
//! The work on the Mac is done by next-to-macos.sh (see the build crate).

use crate::build::{self, clock};
use crate::style::{self, Role, say};
use crate::{Failure, prompt};
use muxtra_build::disk::{self, Part, SECTOR};
use muxtra_build::next_to_macos as ntm;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Instant;

pub struct Options<'a> {
    pub host: &'a str,
    pub size: Option<&'a str>,
    pub yes: bool,
    pub no_ssh_config: bool,
    /// The person says Secure Boot is off (needed on T2 Macs).
    pub secure_boot_off: bool,
    /// Muxtra's first start erases macOS and takes the whole drive.
    pub whole_drive: bool,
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

pub fn run(manifest: &Path, opts: Options) -> Result<(), Failure> {
    let p = build::prepare(manifest)?;
    let o = style::progress();
    let bytes = match opts.size {
        Some(s) => ntm::parse_size(s)?,
        None if opts.whole_drive => ntm::WHOLE_DRIVE_BYTES,
        None => ntm::DEFAULT_BYTES,
    };
    let host = opts.host;
    let model = p.manifest.system.mac.clone();

    // Ask the Mac first, so nobody waits for a build only to hear it is wrong.
    let facts = ssh(host)
        .arg(ntm::PRECHECK)
        .stdin(Stdio::null())
        .output()
        .map_err(|_| Failure("Could not run ssh on this Mac.".to_string()))?;
    if !facts.status.success() {
        return Err(Failure(format!(
            "Could not reach {host} over SSH. Turn on Remote Login on that Mac (System Settings, General, Sharing), check that `ssh {host}` works from here, then try again."
        )));
    }
    let facts = ntm::MacFacts::parse(&String::from_utf8_lossy(&facts.stdout));
    let notes = ntm::review(
        host,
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

    let interactive = prompt::someone_is_here();
    if opts.whole_drive {
        say(&o.paint(Role::Accent, &ntm::erase_summary(host, &facts)));
        if !opts.yes {
            if !interactive {
                return Err(Failure(
                    "Giving Muxtra the whole drive erases macOS and everything on it. Confirm with --yes.".to_string(),
                ));
            }
            let answer = prompt::ask(&format!("To erase it, type {host}"), None)?;
            if answer.trim() != host {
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
            o.paint(Role::Value, host),
            bytes / 1_000_000_000
        ));
        let answer = prompt::ask("Go ahead? (y/N)", Some("N"))?;
        if !answer.eq_ignore_ascii_case("y") && !answer.eq_ignore_ascii_case("yes") {
            return Err(Failure("Nothing changed.".to_string()));
        }
    }
    let password = if needs_password {
        if !interactive {
            return Err(Failure(format!(
                "sudo on {host} needs a password, and no one is at the keyboard to type it. Run this in a terminal."
            )));
        }
        Some(rpassword::prompt_password(format!(
            "Password for your account on {host} (it will not show): "
        ))?)
    } else {
        None
    };

    if let Some(why) = p.needs_build() {
        say(&o.paint(Role::Dim, why));
        build::build_image(&p, opts.yes)?;
        say("");
    }
    let image = p.image();
    let parts = disk::read_gpt(&read_head(&image)?)?;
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
        o.paint(Role::Value, host),
        o.paint(Role::Dim, "next to macOS, over the network.")
    ));
    let started = Instant::now();
    let mut child = ssh(host)
        .arg(ntm::remote_command(
            &model,
            bytes,
            root.bytes() / ntm::MAX_SECTOR * ntm::MAX_SECTOR,
            home.bytes() / ntm::MAX_SECTOR * ntm::MAX_SECTOR,
            password.is_some(),
            opts.whole_drive,
        ))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| Failure("Could not run ssh on this Mac.".to_string()))?;
    let mut input = child.stdin.take().expect("piped");
    let image_path = image.clone();
    let feeder = thread::spawn(move || -> Result<(), Failure> {
        if let Some(pw) = password {
            input.write_all(format!("{pw}\n").as_bytes())?;
        }
        for (name, part) in [("root", &root), ("home", &home), ("esp", &esp)] {
            send_part(&mut input, &image_path, name, part)?;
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
    if !opts.no_ssh_config
        && p.manifest
            .modules
            .remote
            .contains(&muxtra_manifest::Remote::Ssh)
    {
        crate::poof::add_ssh_host(name, &p.manifest.user.name, &p.identities)?;
    }
    let out = style::out();
    println!(
        "{} Muxtra is on {host}, next to macOS. {}",
        out.paint(Role::Ok, "✓"),
        out.paint(Role::Dim, &format!("({})", clock(started.elapsed())))
    );
    if opts.whole_drive {
        println!(
            "Nothing is erased yet. Restart {host} holding the Option key and pick {}, the one with a plain gray drive. That first start makes Muxtra the startup disk, erases macOS and everything else on the drive, and restarts once by itself; after that, Muxtra has the whole drive.",
            out.paint(Role::Value, "\"EFI Boot\"")
        );
        println!(
            "To keep macOS after all, do not start Muxtra: remove its partitions in Disk Utility instead."
        );
        return Ok(());
    }
    println!(
        "Restart {host} holding the Option key and pick {}, the one with a plain gray drive. macOS does not let anything choose the startup disk for it, so this one start needs the keyboard. After that, Muxtra is the startup disk.",
        out.paint(Role::Value, "\"EFI Boot\"")
    );
    println!(
        "To start macOS, hold Option at startup. To make macOS the startup disk again, run `sudo muxtra-slot startup-disk before` on Muxtra."
    );
    Ok(())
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

/// Sends one partition of the image: only the parts that hold data.
fn send_part(out: &mut impl Write, image: &Path, name: &str, part: &Part) -> Result<(), Failure> {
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
    let (extents, usable) = ntm::plan_extents(&raw, size);
    out.write_all(ntm::part_header(name, usable).as_bytes())?;
    let mut sha = Sha256::new();
    let mut f = &file;
    let mut buf = vec![0u8; 8 << 20];
    for (off, len) in extents {
        out.write_all(ntm::data_header(off, len).as_bytes())?;
        f.seek(SeekFrom::Start(base + off))?;
        let mut left = len;
        while left > 0 {
            let n = left.min(buf.len() as u64) as usize;
            f.read_exact(&mut buf[..n])?;
            sha.update(&buf[..n]);
            out.write_all(&buf[..n])?;
            left -= n as u64;
        }
    }
    let hex: String = sha.finalize().iter().map(|b| format!("{b:02x}")).collect();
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
            send_part(&mut stream, &image, name, p).unwrap();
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
