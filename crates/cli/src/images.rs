//! Ready-made images: one per family of Macs, built and tested by the
//! release pipeline and published with each release. They let a Mac that
//! cannot build (no QEMU) get Muxtra: `muxtra poof --next-to-macos` on the
//! Mac itself downloads the one for this version of the CLI, checks it, and
//! writes the person's settings into it.
//!
//! Also the hidden `muxtra image` command the release pipeline and the VM
//! tests use: build a family's image, and write settings into a copy.

use crate::build::{self, clock};
use crate::style::{self, Role, say};
use crate::{Failure, ManifestArgs, host};
use clap::{Args, Subcommand};
use muxtra_build::disk::{self, Part, SECTOR};
use muxtra_build::setup::{self, Family, Settings};
use std::fs;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

/// This CLI's version: it installs the images made for it.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Where releases live, unless MUXTRA_RELEASES_URL says otherwise (tests).
const RELEASES: &str = "https://github.com/svvayyy/Muxtra/releases/download";

/// SHA-256 of each family's compressed image, built into release builds of
/// the CLI by the release pipeline, so a downloaded image is checked against
/// what this very CLI was released with. Without them (a build from
/// source), the release's SHA256SUMS file is used.
fn pinned_sha256(family: Family) -> Option<&'static str> {
    match family {
        Family::Intel => option_env!("MUXTRA_IMAGE_SHA256_INTEL"),
        Family::T2 => option_env!("MUXTRA_IMAGE_SHA256_T2"),
    }
    .filter(|s| s.len() == 64)
}

#[derive(Args)]
pub struct ImageArgs {
    #[command(subcommand)]
    command: ImageCommand,
}

#[derive(Subcommand)]
enum ImageCommand {
    /// Build a family's ready-made image (no user, keys or Wi-Fi in it)
    Build {
        /// intel (Macs without a T2 chip) or t2
        #[arg(long)]
        family: String,
        /// Where to write the image
        #[arg(long)]
        out: PathBuf,
        /// Say yes to installing QEMU if it is missing
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Copy a ready-made image with the settings from muxtra.toml written
    /// into it, as an install would (for tests)
    Settings {
        #[command(flatten)]
        manifest: ManifestArgs,
        /// The ready-made image
        #[arg(long)]
        image: PathBuf,
        /// Where to write the copy
        #[arg(long)]
        out: PathBuf,
    },
    /// Write the settings file muxtra.toml makes (secrets included) to a
    /// file only you can read
    ShowSettings {
        #[command(flatten)]
        manifest: ManifestArgs,
        /// intel or t2
        #[arg(long)]
        family: String,
        /// Where to write it
        #[arg(long)]
        out: PathBuf,
    },
}

pub fn run(args: ImageArgs) -> Result<(), Failure> {
    match args.command {
        ImageCommand::Build { family, out, yes } => {
            let family = parse_family(&family)?;
            let plan = muxtra_build::plan_family(family, VERSION);
            let name = format!("muxtra-{family}");
            let dir = out
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
                .to_path_buf();
            fs::create_dir_all(&dir)?;
            let built = build::build_raw(
                &build::Job {
                    name: &name,
                    config_sh: &plan.config_sh,
                    debian: setup::IMAGE_DEBIAN,
                    apple_firmware: None,
                    build_dir: &dir,
                    project_dir: None,
                },
                yes,
            )?;
            if built != out {
                fs::rename(&built, &out)?;
            }
            println!("{}", out.display());
            Ok(())
        }
        ImageCommand::Settings {
            manifest,
            image,
            out,
        } => {
            let p = build::prepare_for(&manifest.manifest, true)?;
            if same_file(&image, &out) {
                return Err(Failure(
                    "--out must be a new file, not the image itself.".to_string(),
                ));
            }
            let (_, _, family) = placeholder_in(&image)?.ok_or_else(not_ready_made)?;
            let settings = settings_for(&p, family)?;
            let text = setup::render(&settings);
            // The copy holds the settings, secrets included: only its owner
            // reads it, and it appears under its name only when complete.
            let partial = unique_beside(&out);
            if let Err(e) = sparse_copy(&image, &partial) {
                let _ = fs::remove_file(&partial);
                return Err(e);
            }
            let (at, _, _) = placeholder_in(&partial)?.ok_or_else(not_ready_made)?;
            let mut f = fs::OpenOptions::new().write(true).open(&partial)?;
            f.seek(SeekFrom::Start(at))?;
            f.write_all(&setup::fill(&text).map_err(Failure)?)?;
            f.sync_all()?;
            fs::rename(&partial, &out)?;
            println!("{}", out.display());
            Ok(())
        }
        ImageCommand::ShowSettings {
            manifest,
            family,
            out,
        } => {
            let p = build::prepare_for(&manifest.manifest, true)?;
            let settings = settings_for(&p, parse_family(&family)?)?;
            // A new file only: never one that is already there.
            private_file(&out)?.write_all(setup::render(&settings).as_bytes())?;
            println!("{}", out.display());
            Ok(())
        }
    }
}

fn parse_family(id: &str) -> Result<Family, Failure> {
    Family::from_id(id).ok_or_else(|| {
        Failure(format!(
            "\"{id}\" is not a family of Macs. Use intel (no T2 chip) or t2."
        ))
    })
}

/// The settings a ready-made image needs for this muxtra.toml.
pub fn settings_for(p: &build::Prepared, family: Family) -> Result<Settings, Failure> {
    Ok(setup::from_manifest(&p.manifest, &p.inputs, family)?)
}

fn not_ready_made() -> Failure {
    Failure(
        "This image has no place for settings, so it is not a ready-made image. Use one from a Muxtra release, or one made with `muxtra image build`.".to_string(),
    )
}

/// A new, unused path in the same folder as `path`.
fn unique_beside(path: &Path) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!(".{name}.{}.{nanos}.tmp", std::process::id()))
}

/// True when both paths name the same file.
fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// A new file only its owner can read and write.
fn private_file(path: &Path) -> Result<fs::File, Failure> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .map_err(|e| Failure(format!("Could not make {}: {e}", path.display())))
}

/// Where the settings placeholder is in an image: (byte offset in the
/// image, offset inside the boot partition, the family it is for). None
/// when the image has none (an image built from muxtra.toml).
pub fn placeholder_in(image: &Path) -> Result<Option<(u64, u64, Family)>, Failure> {
    let esp = esp_of(image)?;
    let file = fs::File::open(image)?;
    let mut f = &file;
    let base = esp.offset();
    let mut pos = 0;
    let chunk = 8u64 << 20;
    let mut buf = Vec::new();
    while pos < esp.bytes() {
        let (start, end) = crate::poof::next_data(&file, base + pos, base + esp.bytes());
        if start >= base + esp.bytes() {
            break;
        }
        // Read each run of data in chunks that overlap by a placeholder.
        let mut at = start - start % 512;
        while at < end {
            let len = (end - at).min(chunk + setup::SLOT_BYTES as u64);
            buf.resize(len as usize, 0);
            f.seek(SeekFrom::Start(at))?;
            f.read_exact(&mut buf)?;
            if let Some((i, family)) = setup::find_placeholder(&buf) {
                let abs = at + i as u64;
                return Ok(Some((abs, abs - base, family)));
            }
            at += chunk;
        }
        pos = end - base;
    }
    Ok(None)
}

fn esp_of(image: &Path) -> Result<Part, Failure> {
    let mut head = vec![0u8; 34 * SECTOR as usize];
    fs::File::open(image)
        .map_err(|_| Failure(format!("Could not open {}.", image.display())))?
        .read_exact(&mut head)?;
    disk::read_gpt(&head)?
        .into_iter()
        .find(|p| p.name == "muxtra-efi")
        .ok_or_else(|| Failure("The image has no boot partition.".to_string()))
}

/// Copies an image into a new file only its owner reads, keeping it sparse
/// (only the parts with data).
fn sparse_copy(from: &Path, to: &Path) -> Result<(), Failure> {
    let src =
        fs::File::open(from).map_err(|_| Failure(format!("Could not open {}.", from.display())))?;
    let size = src.metadata()?.len();
    let dst = private_file(to)?;
    dst.set_len(size)?;
    let (mut r, mut w) = (&src, &dst);
    let mut buf = vec![0u8; 8 << 20];
    let mut pos = 0;
    while pos < size {
        let (start, end) = crate::poof::next_data(&src, pos, size);
        if start >= size {
            break;
        }
        let mut at = start;
        while at < end {
            let n = (end - at).min(buf.len() as u64) as usize;
            r.seek(SeekFrom::Start(at))?;
            r.read_exact(&mut buf[..n])?;
            w.seek(SeekFrom::Start(at))?;
            w.write_all(&buf[..n])?;
            at += n as u64;
        }
        pos = end;
    }
    dst.sync_all()?;
    Ok(())
}

/// The family's image for this CLI's version: from the cache, or
/// downloaded from the release, checked, and unpacked.
pub fn ready_made(family: Family) -> Result<PathBuf, Failure> {
    let dir = host::cache_dir().join("images");
    fs::create_dir_all(&dir)?;
    let image = dir.join(format!("muxtra-{VERSION}-{family}.img"));
    let stamp = dir.join(format!("muxtra-{VERSION}-{family}.sha256"));
    let asset = family.asset(VERSION);
    let base = std::env::var("MUXTRA_RELEASES_URL")
        .map(|u| u.trim_end_matches('/').to_string())
        .unwrap_or_else(|_| format!("{RELEASES}/v{VERSION}"));
    let o = style::progress();
    let want = match pinned_sha256(family) {
        Some(sum) => sum.to_string(),
        None => {
            let sums = curl_text(&format!("{base}/SHA256SUMS")).map_err(|_| no_release(family))?;
            sums.lines()
                .find_map(|l| {
                    let (sum, name) = l.split_once(char::is_whitespace)?;
                    (name.trim().trim_start_matches('*') == asset && sum.len() == 64)
                        .then(|| sum.to_ascii_lowercase())
                })
                .ok_or_else(|| no_release(family))?
        }
    };
    // The unpacked image is used only while it still has exactly the data
    // it was unpacked with.
    if image.is_file()
        && let Ok(saved) = fs::read_to_string(&stamp)
        && let Some((sum, digest)) = saved.trim().split_once(' ')
        && sum == want
        && sparse_digest(&image)? == digest
    {
        return Ok(image);
    }
    let _ = fs::remove_file(&stamp);
    let zst = dir.join(format!("{asset}.download"));
    say(&format!(
        "{} {} {}",
        o.paint(Role::Accent, "Downloading"),
        o.paint(Role::Value, &asset),
        o.paint(
            Role::Dim,
            &format!("(the ready-made Muxtra for {}).", family.name())
        )
    ));
    let started = Instant::now();
    let status = Command::new("curl")
        .args(["-fL", "--retry", "3", "--progress-bar", "-o"])
        .arg(&zst)
        .arg(format!("{base}/{asset}"))
        .status()
        .map_err(|_| Failure("Could not run curl to download the image.".to_string()))?;
    if !status.success() {
        let _ = fs::remove_file(&zst);
        return Err(Failure(format!(
            "Downloading {asset} failed. Check this Mac's internet connection and try again."
        )));
    }
    let got = host::sha256_file(&zst)?;
    if got != want {
        let _ = fs::remove_file(&zst);
        return Err(Failure(format!(
            "The downloaded {asset} does not match its checksum, so it was not used. Try again; if it keeps happening, the download is being changed on the way."
        )));
    }
    say(&o.paint(Role::Dim, "  Checked. Unpacking..."));
    let partial = dir.join(format!("muxtra-{VERSION}-{family}.img.partial"));
    unpack(&zst, &partial)?;
    let _ = fs::remove_file(&zst);
    let digest = sparse_digest(&partial)?;
    fs::rename(&partial, &image)?;
    fs::write(&stamp, format!("{want} {digest}\n"))?;
    say(&format!(
        "  {} {}",
        o.paint(Role::Ok, "✓"),
        o.paint(
            Role::Dim,
            &format!("Ready in {}.", clock(started.elapsed()))
        )
    ));
    Ok(image)
}

fn no_release(family: Family) -> Failure {
    Failure(format!(
        "There is no ready-made image for {} in Muxtra {VERSION} yet. Use --image with one you have, or build your own with `muxtra build` on a Mac that can (it needs QEMU).",
        family.name()
    ))
}

fn curl_text(url: &str) -> Result<String, Failure> {
    let out = Command::new("curl").args(["-fsSL", url]).output()?;
    if !out.status.success() {
        return Err(Failure(format!("Could not download {url}.")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Unpacks a zstd-compressed image into a sparse file: runs of zeros are
/// skipped instead of written, so a 10 GB image takes only what it holds.
pub fn unpack(zst: &Path, out: &Path) -> Result<(), Failure> {
    let input = BufReader::new(fs::File::open(zst)?);
    let mut decoder = ruzstd::decoding::StreamingDecoder::new(input)
        .map_err(|e| Failure(format!("The image is not a zstd file: {e}")))?;
    let mut file = fs::File::create(out)?;
    let mut buf = vec![0u8; 1 << 20];
    let mut pos: u64 = 0;
    loop {
        let mut filled = 0;
        while filled < buf.len() {
            let n = decoder
                .read(&mut buf[filled..])
                .map_err(|e| Failure(format!("The image could not be unpacked: {e}")))?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        if filled == 0 {
            break;
        }
        let chunk = &buf[..filled];
        if chunk.iter().all(|&b| b == 0) {
            file.seek(SeekFrom::Current(filled as i64))?;
        } else {
            file.write_all(chunk)?;
        }
        pos += filled as u64;
        if filled < buf.len() {
            break;
        }
    }
    file.set_len(pos)?;
    file.sync_all()?;
    Ok(())
}

/// SHA-256 over every run of data in a sparse file: its offset, its length
/// and its bytes. Holes read as nothing, so a 10 GB image that holds 2 GB
/// is read in seconds.
fn sparse_digest(path: &Path) -> Result<String, Failure> {
    use sha2::{Digest, Sha256};
    let file = fs::File::open(path)?;
    let size = file.metadata()?.len();
    let mut f = &file;
    let mut sha = Sha256::new();
    sha.update(size.to_le_bytes());
    let mut buf = vec![0u8; 8 << 20];
    let mut pos = 0;
    while pos < size {
        let (start, end) = crate::poof::next_data(&file, pos, size);
        if start >= size {
            break;
        }
        sha.update(start.to_le_bytes());
        sha.update((end - start).to_le_bytes());
        f.seek(SeekFrom::Start(start))?;
        let mut left = end - start;
        while left > 0 {
            let n = left.min(buf.len() as u64) as usize;
            f.read_exact(&mut buf[..n])?;
            sha.update(&buf[..n]);
            left -= n as u64;
        }
        pos = end;
    }
    Ok(sha.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// A ready-made image to use: the one given with --image, or the download.
pub fn pick(image: Option<&Path>, family: Family) -> Result<PathBuf, Failure> {
    match image {
        Some(path) if path.is_file() => {
            if path.extension().is_some_and(|e| e == "zst") {
                let out = host::cache_dir()
                    .join("images")
                    .join(format!("from-file-{family}.img"));
                fs::create_dir_all(out.parent().expect("has a parent"))?;
                say(&style::progress().paint(Role::Dim, "Unpacking the image..."));
                unpack(path, &out)?;
                Ok(out)
            } else {
                Ok(path.to_path_buf())
            }
        }
        Some(path) => Err(Failure(format!("There is no image at {}.", path.display()))),
        None => ready_made(family),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_is_found_in_an_image_and_unpack_keeps_holes() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("x.img");
        // A GPT with one muxtra-efi partition at 1 MiB, 8 MiB long.
        let parts = vec![Part {
            name: "muxtra-efi".into(),
            type_guid: [1; 16],
            first: 2048,
            last: 2048 + 16384 - 1,
        }];
        let total = 32 * 2048u64;
        let tables = disk::tables(&parts, total, || [7u8; 16]);
        let f = fs::File::create(&image).unwrap();
        f.set_len(total * SECTOR).unwrap();
        let mut f = f;
        f.write_all(&tables.head).unwrap();
        f.seek(SeekFrom::Start(tables.tail_offset)).unwrap();
        f.write_all(&tables.tail).unwrap();
        let at = 2048 * SECTOR + 3 * 1024 * 1024 + 4096;
        f.seek(SeekFrom::Start(at)).unwrap();
        f.write_all(&setup::placeholder(Family::Intel)).unwrap();
        drop(f);
        assert_eq!(
            placeholder_in(&image).unwrap(),
            Some((at, at - 2048 * SECTOR, Family::Intel))
        );
        assert_eq!(
            sparse_digest(&image).unwrap(),
            sparse_digest(&image).unwrap()
        );

        let copy = dir.path().join("y.img");
        sparse_copy(&image, &copy).unwrap();
        // Never over a file that is there already.
        assert!(sparse_copy(&image, &copy).is_err());
        let temp = unique_beside(&copy);
        assert_eq!(temp.parent(), copy.parent());
        assert!(
            temp.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".y.img.")
        );
        assert_eq!(fs::read(&copy).unwrap(), fs::read(&image).unwrap());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&copy).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        // Any change to the data shows in the digest.
        let before = sparse_digest(&copy).unwrap();
        let mut f = fs::OpenOptions::new().write(true).open(&copy).unwrap();
        f.seek(SeekFrom::Start(at + 10)).unwrap();
        f.write_all(b"x").unwrap();
        drop(f);
        assert_ne!(sparse_digest(&copy).unwrap(), before);
        assert!(same_file(&copy, &copy) && !same_file(&copy, &image));

        // Packed with zstd and unpacked: the same bytes.
        let zst = dir.path().join("x.img.zst");
        fs::write(
            &zst,
            ruzstd::encoding::compress_to_vec(
                fs::read(&image).unwrap().as_slice(),
                ruzstd::encoding::CompressionLevel::Fastest,
            ),
        )
        .unwrap();
        let back = dir.path().join("z.img");
        unpack(&zst, &back).unwrap();
        assert_eq!(fs::read(&back).unwrap(), fs::read(&image).unwrap());
    }
}
