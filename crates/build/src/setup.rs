//! Ready-made images and their first start.
//!
//! A ready-made image (one per [`Family`] of Macs, built in CI from the same
//! builder and published with each release) has no user, keys, name or
//! Wi-Fi in it. The installer writes those to the boot partition as a small
//! settings file (`muxtra/setup/settings`), and the image's first start
//! (`/usr/lib/muxtra/setup` on the Mac) applies it, then wipes it.
//!
//! The image already holds a placeholder for that file, a fixed run of
//! bytes in one piece, so the settings can be written into an image without
//! a FAT driver: find [`PLACEHOLDER_MAGIC`] and overwrite [`SLOT_BYTES`]
//! bytes there (see [`find_placeholder`] and [`fill`]).
//!
//! Nothing here touches the disk or the network.

use crate::hardware;
use crate::{NODE_LTS, PlanError, wifi};
use muxtra_manifest::{Manifest, Network, Remote};
use std::fmt;

/// The script that runs the first start on the Mac (/usr/lib/muxtra/setup).
pub const SETUP_SH: &str = include_str!("../assets/muxtra-setup");

/// The first line of the settings file, and its format version.
pub const HEADER: &str = "muxtra-setup 1";

/// How the placeholder a ready-made image ships with starts. The family
/// follows, then a newline: `muxtra-setup-placeholder 1 intel`.
pub const PLACEHOLDER_MAGIC: &[u8] = b"muxtra-setup-placeholder 1 ";

/// Size of the placeholder, and so the most the settings may take.
pub const SLOT_BYTES: usize = 64 * 1024;

/// Where the settings file lives on the boot partition.
pub const ESP_PATH: &str = "muxtra/setup/settings";

/// The Debian release ready-made images are built from.
pub const IMAGE_DEBIAN: &str = "trixie";

/// Groups of Macs that share one ready-made image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// Intel Macs without a T2 chip (no chip, or the T1).
    Intel,
    /// Intel Macs with Apple's T2 chip.
    T2,
}

impl Family {
    pub const ALL: [Family; 2] = [Family::Intel, Family::T2];

    pub fn id(self) -> &'static str {
        match self {
            Family::Intel => "intel",
            Family::T2 => "t2",
        }
    }

    pub fn from_id(id: &str) -> Option<Family> {
        Family::ALL.into_iter().find(|f| f.id() == id)
    }

    /// What people call it.
    pub fn name(self) -> &'static str {
        match self {
            Family::Intel => "Intel Macs without a T2 chip",
            Family::T2 => "Intel Macs with a T2 chip",
        }
    }

    /// The family for a Mac model. `t2_seen` is what the Mac itself says
    /// (macOS lists the T2 chip), for models Muxtra does not know yet.
    pub fn for_model(model: &str, t2_seen: bool) -> Family {
        if t2_seen || hardware::is_t2(model) {
            Family::T2
        } else {
            Family::Intel
        }
    }

    /// The release file name of this family's image for a Muxtra version.
    pub fn asset(self, version: &str) -> String {
        format!("muxtra-{version}-{}.img.zst", self.id())
    }
}

impl fmt::Display for Family {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// Everything the first start sets up. Secrets (the password hash and the
/// Wi-Fi keys) are wiped from the Mac once they are applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The family of the image these settings are for. Kept in the file,
    /// so an image with settings in it still says which Macs it is for.
    pub family: Option<Family>,
    pub name: String,
    pub user: String,
    /// SHA-512 crypt hash, never the password.
    pub password_hash: Option<String>,
    pub sudo_password: bool,
    /// The keys from muxtra.toml: they sign in, and approve unlocks and
    /// updates of locked parts.
    pub ssh_keys: Vec<String>,
    /// More keys that may only sign in (like the ones the Mac already let
    /// in under macOS). Never approvers.
    pub login_keys: Vec<String>,
    /// iwd files: (file name, contents). Contents hold the derived WPA key,
    /// never the Wi-Fi password.
    pub wifi: Vec<(String, String)>,
    pub agents: Vec<String>,
    /// Debian packages to add at the first start (needs the internet when
    /// the image does not have them).
    pub tools: Vec<String>,
    /// Services to start at boot.
    pub start: Vec<String>,
    pub tailscale_server: Option<String>,
    /// Kernel options this model needs beyond the image's own.
    pub kernel_args: Vec<String>,
    pub locked: Vec<String>,
    pub ssh: bool,
    pub ethernet: bool,
    pub thunderbolt: bool,
    pub wifi_on: bool,
    pub bluetooth: bool,
    pub wifi_power_save: bool,
    /// Minutes with no typing before the screen turns off; 0 keeps it on.
    /// Settings written before this existed do not say: then it is
    /// [`muxtra_manifest::SCREEN_OFF_MINUTES`].
    pub screen_off_minutes: u8,
    /// Closing the lid puts the Mac to sleep. Settings written before
    /// this existed do not say: then closing the lid does nothing.
    pub sleep_on_lid_close: bool,
    /// Build Broadcom's wl Wi-Fi driver on the Mac at the first start.
    pub wl: bool,
}

impl Default for Settings {
    /// What a settings file that says nothing means: everything off or
    /// empty, and the screen turning off after the usual time.
    fn default() -> Settings {
        Settings {
            family: None,
            name: String::new(),
            user: String::new(),
            password_hash: None,
            sudo_password: false,
            ssh_keys: Vec::new(),
            login_keys: Vec::new(),
            wifi: Vec::new(),
            agents: Vec::new(),
            tools: Vec::new(),
            start: Vec::new(),
            tailscale_server: None,
            kernel_args: Vec::new(),
            locked: Vec::new(),
            ssh: false,
            ethernet: false,
            thunderbolt: false,
            wifi_on: false,
            bluetooth: false,
            wifi_power_save: false,
            screen_off_minutes: SCREEN_OFF_DEFAULT,
            sleep_on_lid_close: false,
            wl: false,
        }
    }
}

/// The usual minutes before the screen turns off, as the settings hold it.
const SCREEN_OFF_DEFAULT: u8 = muxtra_manifest::SCREEN_OFF_MINUTES as u8;
/// The most minutes the settings may ask for.
const SCREEN_OFF_MAX: u8 = muxtra_manifest::SCREEN_OFF_MINUTES_MAX as u8;

/// Reads `screen-off-minutes`: 0 to 60 in plain digits, exactly what the
/// first start accepts.
fn screen_minutes(text: &str) -> Result<u8, String> {
    let plain = !text.is_empty()
        && text.len() <= 2
        && text.bytes().all(|b| b.is_ascii_digit())
        && (text == "0" || !text.starts_with('0'));
    text.parse::<u8>()
        .ok()
        .filter(|m| plain && *m <= SCREEN_OFF_MAX)
        .ok_or_else(|| format!("\"{text}\" is not a number of minutes from 0 to {SCREEN_OFF_MAX}."))
}

/// Firmware and driver packages a family's image carries: everything its
/// Macs need, except what may not be shared built (Broadcom's wl driver is
/// built at the first start on the Macs that need it).
pub fn family_packages(family: Family) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = hardware::COMMON_PACKAGES.to_vec();
    let more: &[&str] = match family {
        // AMD graphics (15-inch MacBook Pros), and the iMac's Ethernet
        // firmware.
        Family::Intel => &["firmware-amd-graphics", "firmware-misc-nonfree"],
        // AMD graphics, and DKMS with kernel headers for t2bce.
        Family::T2 => &["firmware-amd-graphics", "dkms", "linux-headers-amd64"],
    };
    out.extend(more.iter().filter(|p| !out.contains(p)).collect::<Vec<_>>());
    out
}

/// Drivers a family's image loads early: the SPI keyboard of the 2015-2017
/// MacBook Pros. Harmless on Macs without one.
pub fn family_early_modules(family: Family) -> Vec<&'static str> {
    match family {
        Family::Intel => hardware::SPI_INPUT.to_vec(),
        Family::T2 => Vec::new(),
    }
}

/// Kernel options every image of a family already has.
pub fn family_kernel_args(family: Family) -> Vec<String> {
    match family {
        Family::Intel => Vec::new(),
        Family::T2 => hardware::T2_KERNEL_ARGS
            .iter()
            .map(|a| a.to_string())
            .collect(),
    }
}

/// Settings for a ready-made image from muxtra.toml, or why that image
/// cannot give what muxtra.toml asks for (then `muxtra build` can).
pub fn from_manifest(
    manifest: &Manifest,
    inputs: &crate::Inputs,
    family: Family,
) -> Result<Settings, PlanError> {
    let refuse = |why: String| {
        Err(PlanError(format!(
            "{why} The ready-made image cannot do that. Change muxtra.toml, or build your own image with `muxtra build` on a Mac that can (it needs QEMU)."
        )))
    };
    if manifest.base.debian != IMAGE_DEBIAN {
        return refuse(format!(
            "muxtra.toml asks for Debian \"{}\", and ready-made images are Debian \"{IMAGE_DEBIAN}\".",
            manifest.base.debian
        ));
    }
    let remote = &manifest.modules.remote;
    for r in remote {
        if !matches!(
            r,
            Remote::Ssh | Remote::Mosh | Remote::Tailscale | Remote::Wireguard
        ) {
            return refuse(format!(
                "modules.remote has \"{}\".",
                crate::remote_name(*r)
            ));
        }
    }
    if manifest.user.password && inputs.password_hash.is_none() {
        return Err(PlanError(
            "muxtra.toml says there is a password, but muxtra.secrets has none. Run `muxtra passwd` to set it again, or `muxtra passwd --remove`.".to_string(),
        ));
    }
    let ssh = remote.contains(&Remote::Ssh);
    if ssh && inputs.ssh_keys.is_empty() {
        return Err(PlanError(
            "SSH is on but there are no keys to let you in.".to_string(),
        ));
    }
    let mut tools = Vec::new();
    for tool in &manifest.modules.tools {
        match crate::node_version(tool)? {
            Some(major) if major != NODE_LTS => {
                return refuse(format!(
                    "modules.tools has \"{tool}\", and ready-made images come with Node.js {NODE_LTS}."
                ));
            }
            Some(_) => {}
            None if crate::is_package_name(tool) => tools.push(tool.clone()),
            None => {
                return Err(PlanError(format!(
                    "\"{tool}\" in modules.tools is not a Debian package name. Use names like \"git\", \"ripgrep\" or \"node@24\"."
                )));
            }
        }
    }
    if remote.contains(&Remote::Wireguard) {
        tools.push("wireguard-tools".to_string());
    }
    let mut start: Vec<String> = manifest
        .boot
        .start
        .iter()
        .map(|s| if s == "sshd" { "ssh" } else { s }.to_string())
        .collect();
    start.dedup();
    for s in &start {
        if !is_unit_name(s) {
            return Err(PlanError(format!(
                "\"{s}\" in boot.start is not a service name."
            )));
        }
    }
    let network = &manifest.modules.network;
    let wifi_on = network.contains(&Network::Wifi);
    let model = &manifest.system.mac;
    let own = family_kernel_args(family);
    let mut kernel_args: Vec<String> = hardware::kernel_args(model)
        .into_iter()
        .filter(|a| !own.contains(a))
        .collect();
    if wifi_on
        && let Some(country) = inputs
            .wifi_country
            .as_deref()
            .filter(|c| c.len() == 2 && c.chars().all(|ch| ch.is_ascii_uppercase()))
    {
        kernel_args.push(format!("cfg80211.ieee80211_regdom={country}"));
    }
    let wifi = if wifi_on {
        inputs
            .wifi
            .iter()
            .map(|n| (wifi::iwd_file(&n.ssid), wifi::iwd_config(n)))
            .collect()
    } else {
        Vec::new()
    };
    let tailscale_server = manifest
        .tailscale
        .as_ref()
        .and_then(|t| t.server.clone())
        .filter(|_| remote.contains(&Remote::Tailscale));
    if let Some(server) = &tailscale_server
        && !is_url(server)
    {
        return Err(PlanError(format!(
            "tailscale.server \"{server}\" is not a web address like https://headscale.example.com."
        )));
    }
    let settings = Settings {
        name: manifest.system.name.clone(),
        user: manifest.user.name.clone(),
        password_hash: inputs.password_hash.clone(),
        sudo_password: manifest.user.sudo_password,
        ssh_keys: if ssh {
            inputs.ssh_keys.clone()
        } else {
            Vec::new()
        },
        login_keys: Vec::new(),
        wifi,
        agents: manifest
            .modules
            .agents
            .iter()
            .map(|a| a.id().to_string())
            .collect(),
        tools,
        start,
        tailscale_server,
        kernel_args,
        locked: manifest
            .boot
            .locked
            .iter()
            .map(|l| l.id().to_string())
            .collect(),
        ssh,
        ethernet: network.contains(&Network::Ethernet),
        thunderbolt: network.contains(&Network::Thunderbolt),
        wifi_on,
        bluetooth: manifest.hardware.bluetooth,
        wifi_power_save: manifest.hardware.wifi_power_save,
        screen_off_minutes: screen_minutes(&manifest.hardware.screen_off_minutes.to_string())
            .map_err(|_| {
                PlanError(format!(
                    "hardware.screen_off_minutes is {}, but it counts minutes from 1 to {SCREEN_OFF_MAX}. Use 0 to keep the screen on.",
                    manifest.hardware.screen_off_minutes
                ))
            })?,
        sleep_on_lid_close: manifest.hardware.sleep_on_lid_close,
        // Only with Wi-Fi on: without it, the driver is not needed and must
        // not hold up the first start.
        wl: wifi_on && hardware::packages(model).contains(&"broadcom-sta-dkms"),
        family: Some(family),
    };
    check(&settings).map_err(PlanError)?;
    Ok(settings)
}

fn yes(on: bool) -> &'static str {
    if on { "yes" } else { "no" }
}

/// The settings file, as the first start reads it: one `key value` per
/// line, ending with `end`. Free-form values (Wi-Fi files) are base64.
pub fn render(s: &Settings) -> String {
    let mut out = format!("{HEADER}\n");
    let mut line = |k: &str, v: &str| {
        out.push_str(k);
        out.push(' ');
        out.push_str(v);
        out.push('\n');
    };
    if let Some(family) = s.family {
        line("family", family.id());
    }
    line("name", &s.name);
    line("user", &s.user);
    if let Some(hash) = &s.password_hash {
        line("password", hash);
    }
    line("sudo-password", yes(s.sudo_password));
    for key in &s.ssh_keys {
        line("key", key.trim());
    }
    for key in &s.login_keys {
        line("login-key", key.trim());
    }
    for (file, contents) in &s.wifi {
        line(
            "wifi",
            &format!(
                "{} {}",
                crate::base64(file.as_bytes()),
                crate::base64(contents.as_bytes())
            ),
        );
    }
    for a in &s.agents {
        line("agent", a);
    }
    for t in &s.tools {
        line("tool", t);
    }
    for u in &s.start {
        line("start", u);
    }
    if let Some(server) = &s.tailscale_server {
        line("tailscale-server", server);
    }
    if !s.kernel_args.is_empty() {
        line("kernel-args", &s.kernel_args.join(" "));
    }
    line("locked", &s.locked.join(","));
    line("ssh", yes(s.ssh));
    line("ethernet", yes(s.ethernet));
    line("thunderbolt", yes(s.thunderbolt));
    line("wifi-on", yes(s.wifi_on));
    line("bluetooth", yes(s.bluetooth));
    line("wifi-power-save", yes(s.wifi_power_save));
    line("screen-off-minutes", &s.screen_off_minutes.to_string());
    line("sleep-on-lid-close", yes(s.sleep_on_lid_close));
    line("wl", yes(s.wl));
    out.push_str("end\n");
    out
}

/// Reads a settings file back (the first start does the same in bash).
pub fn parse(text: &str) -> Result<Settings, String> {
    let mut lines = text.lines();
    if lines.next() != Some(HEADER) {
        return Err("This is not a Muxtra settings file.".to_string());
    }
    let mut s = Settings::default();
    let flag = |v: &str| -> Result<bool, String> {
        match v {
            "yes" => Ok(true),
            "no" => Ok(false),
            _ => Err(format!("\"{v}\" is not yes or no.")),
        }
    };
    let mut ended = false;
    for line in lines {
        if line == "end" {
            ended = true;
            break;
        }
        let (k, v) = line.split_once(' ').unwrap_or((line, ""));
        match k {
            "family" => {
                s.family = Some(Family::from_id(v).ok_or("Unknown family in the settings.")?)
            }
            "name" => s.name = v.to_string(),
            "user" => s.user = v.to_string(),
            "password" => s.password_hash = Some(v.to_string()),
            "sudo-password" => s.sudo_password = flag(v)?,
            "key" => s.ssh_keys.push(v.to_string()),
            "login-key" => s.login_keys.push(v.to_string()),
            "wifi" => {
                let (f, c) = v.split_once(' ').ok_or("A wifi line needs two parts.")?;
                let f = String::from_utf8(unbase64(f)?).map_err(|_| "Bad Wi-Fi file name.")?;
                let c = String::from_utf8(unbase64(c)?).map_err(|_| "Bad Wi-Fi file.")?;
                s.wifi.push((f, c));
            }
            "agent" => s.agents.push(v.to_string()),
            "tool" => s.tools.push(v.to_string()),
            "start" => s.start.push(v.to_string()),
            "tailscale-server" => s.tailscale_server = Some(v.to_string()),
            "kernel-args" => s.kernel_args = v.split_whitespace().map(str::to_string).collect(),
            "locked" => {
                s.locked = v
                    .split(',')
                    .filter(|x| !x.is_empty())
                    .map(str::to_string)
                    .collect()
            }
            "ssh" => s.ssh = flag(v)?,
            "ethernet" => s.ethernet = flag(v)?,
            "thunderbolt" => s.thunderbolt = flag(v)?,
            "wifi-on" => s.wifi_on = flag(v)?,
            "bluetooth" => s.bluetooth = flag(v)?,
            "wifi-power-save" => s.wifi_power_save = flag(v)?,
            "screen-off-minutes" => s.screen_off_minutes = screen_minutes(v)?,
            "sleep-on-lid-close" => s.sleep_on_lid_close = flag(v)?,
            "wl" => s.wl = flag(v)?,
            _ => {}
        }
    }
    if !ended {
        return Err("The settings file is cut off.".to_string());
    }
    check(&s)?;
    Ok(s)
}

/// The same rules the first start applies, so a bad file is refused on
/// the Mac that writes it, not at the first start.
pub fn check(s: &Settings) -> Result<(), String> {
    if muxtra_manifest::check_host_name(&s.name).is_err() {
        return Err(format!("\"{}\" is not a usable machine name.", s.name));
    }
    if !is_user_name(&s.user) {
        return Err(format!("\"{}\" is not a usable user name.", s.user));
    }
    // A hash, or "!" for a password that is locked (no sign-in with one).
    if let Some(h) = &s.password_hash
        && h != "!"
        && !(h.starts_with('$')
            && h.chars()
                .all(|c| c.is_ascii_alphanumeric() || "./$=,".contains(c)))
    {
        return Err("The password hash is not one the Mac can use.".to_string());
    }
    for key in s.ssh_keys.iter().chain(&s.login_keys) {
        if !(key.starts_with("ssh-") || key.starts_with("ecdsa-") || key.starts_with("sk-"))
            || key.chars().any(|c| c.is_control())
        {
            return Err("One of the SSH keys is not a public key.".to_string());
        }
    }
    if s.ssh && s.ssh_keys.is_empty() {
        return Err("SSH is on but there are no keys to let you in.".to_string());
    }
    for (file, contents) in &s.wifi {
        let ok_name = (file.ends_with(".psk") || file.ends_with(".open"))
            && !file.starts_with('.')
            && !file.contains('/')
            && !file.chars().any(|c| c.is_control());
        if !ok_name || contents.contains('\0') {
            return Err("One of the saved Wi-Fi networks is not usable.".to_string());
        }
    }
    for a in &s.agents {
        if !["claude-code", "codex"].contains(&a.as_str()) {
            return Err(format!("Muxtra does not know the agent \"{a}\"."));
        }
    }
    for t in &s.tools {
        if !crate::is_package_name(t) {
            return Err(format!("\"{t}\" is not a Debian package name."));
        }
    }
    for u in &s.start {
        if !is_unit_name(u) {
            return Err(format!("\"{u}\" is not a service name."));
        }
    }
    if let Some(server) = &s.tailscale_server
        && !is_url(server)
    {
        return Err(format!("\"{server}\" is not a web address."));
    }
    for a in &s.kernel_args {
        if !is_kernel_arg(a) {
            return Err(format!("\"{a}\" is not a kernel option Muxtra passes on."));
        }
    }
    for l in &s.locked {
        if !["bootloader", "kernel", "ssh"].contains(&l.as_str()) {
            return Err(format!("\"{l}\" cannot be locked."));
        }
    }
    if s.screen_off_minutes > SCREEN_OFF_MAX {
        return Err(format!(
            "The screen cannot wait {} minutes to turn off: {SCREEN_OFF_MAX} at most.",
            s.screen_off_minutes
        ));
    }
    Ok(())
}

/// Like `me` or `agent_1`: what useradd accepts, kept simple.
fn is_user_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 32
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        && name != "root"
}

fn is_unit_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "@._-".contains(c))
}

fn is_url(text: &str) -> bool {
    (text.starts_with("https://") || text.starts_with("http://"))
        && text.len() <= 200
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ":/._-".contains(c))
}

/// Kernel options are passed on as they are: plain words only, and never a
/// forced screen mode (see `hardware::kernel_args`).
pub fn is_kernel_arg(arg: &str) -> bool {
    !arg.is_empty()
        && arg.len() <= 128
        && !arg.starts_with("video=")
        && !arg.starts_with("root=")
        && !arg.starts_with("init=")
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_.,=:+-".contains(c))
}

/// The bytes the placeholder holds in a fresh image of a family.
pub fn placeholder(family: Family) -> Vec<u8> {
    let mut out = PLACEHOLDER_MAGIC.to_vec();
    out.extend_from_slice(family.id().as_bytes());
    out.push(b'\n');
    out.resize(SLOT_BYTES - 1, b' ');
    out.push(b'\n');
    out
}

/// The settings, padded to exactly the placeholder's size.
pub fn fill(settings_file: &str) -> Result<Vec<u8>, String> {
    let mut out = settings_file.as_bytes().to_vec();
    if out.len() >= SLOT_BYTES {
        return Err("The settings are too big for the image's settings file.".to_string());
    }
    out.resize(SLOT_BYTES - 1, b' ');
    out.push(b'\n');
    Ok(out)
}

/// Where the settings area starts in `data` (searched at 512-byte steps)
/// and the family it is for: an untouched placeholder, or settings already
/// written there (which name their family too).
pub fn find_placeholder(data: &[u8]) -> Option<(usize, Family)> {
    let header = format!("{HEADER}\n");
    (0..data.len().saturating_sub(SLOT_BYTES - 1))
        .step_by(512)
        .find_map(|at| {
            let area = &data[at..at + SLOT_BYTES];
            if area.starts_with(PLACEHOLDER_MAGIC) {
                return Family::ALL
                    .into_iter()
                    .find(|&f| area == &placeholder(f)[..])
                    .map(|f| (at, f));
            }
            if !area.starts_with(header.as_bytes()) || area.last() != Some(&b'\n') {
                return None;
            }
            let text = std::str::from_utf8(area).ok()?;
            parse(text).ok()?.family.map(|f| (at, f))
        })
}

fn unbase64(text: &str) -> Result<Vec<u8>, String> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0;
    for c in text.bytes() {
        if c == b'=' {
            break;
        }
        let v = ALPHABET
            .iter()
            .position(|&a| a == c)
            .ok_or("Bad base64 in the settings.")? as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AGENT: &str = include_str!("../../../starters/agent.toml");
    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample test@example";

    fn inputs() -> crate::Inputs {
        crate::Inputs {
            ssh_keys: vec![KEY.to_string()],
            wifi: vec![wifi::Network {
                ssid: "Cafe Wi-Fi".into(),
                psk: "a".repeat(64),
            }],
            wifi_country: Some("US".into()),
            ..Default::default()
        }
    }

    fn manifest(text: &str) -> Manifest {
        Manifest::parse(text).unwrap()
    }

    #[test]
    fn families() {
        assert_eq!(Family::for_model("MacBookPro16,1", false), Family::T2);
        assert_eq!(Family::for_model("MacBookPro13,3", false), Family::Intel);
        assert_eq!(Family::for_model("Macmini8,1", true), Family::T2);
        assert_eq!(Family::from_id("t2"), Some(Family::T2));
        assert_eq!(
            Family::Intel.asset("1.0.0-beta.1"),
            "muxtra-1.0.0-beta.1-intel.img.zst"
        );
    }

    #[test]
    fn agent_starter_round_trips() {
        let m = manifest(&AGENT.replace("iMac14,4", "MacBookPro13,3"));
        let s = from_manifest(&m, &inputs(), Family::Intel).unwrap();
        assert_eq!(s.name, "agent-box");
        assert_eq!(s.user, "me");
        assert_eq!(s.agents, ["claude-code", "codex"]);
        assert_eq!(s.start, ["ssh", "tailscaled"]);
        assert_eq!(s.tools, ["git"]);
        assert_eq!(s.kernel_args, ["cfg80211.ieee80211_regdom=US"]);
        assert_eq!(s.locked, ["bootloader", "kernel", "ssh"]);
        assert!(!s.wl);
        let text = render(&s);
        assert!(text.starts_with("muxtra-setup 1\nfamily intel\nname agent-box\n"));
        assert!(text.ends_with("screen-off-minutes 10\nsleep-on-lid-close no\nwl no\nend\n"));
        // The Wi-Fi password never appears; only the derived key does.
        assert!(text.contains("wifi "));
        assert_eq!(parse(&text).unwrap(), s);
        // Keys that may only sign in, and a locked password, come through.
        let mut more = s.clone();
        more.login_keys = vec!["ssh-ed25519 AAAAother other@example".into()];
        more.password_hash = Some("!".into());
        let text_more = render(&more);
        assert!(text_more.contains("\nlogin-key ssh-ed25519 AAAAother other@example\n"));
        assert_eq!(parse(&text_more).unwrap(), more);
        more.password_hash = Some("!x".into());
        assert!(parse(&render(&more)).is_err());
        // Padding after `end` is ignored.
        let padded = String::from_utf8(fill(&text).unwrap()).unwrap();
        assert_eq!(padded.len(), SLOT_BYTES);
        assert_eq!(parse(&padded).unwrap(), s);
    }

    #[test]
    fn screen_off_minutes_come_through() {
        let with = |minutes: &str| {
            manifest(&format!(
                "{AGENT}\n[hardware]\nscreen_off_minutes = {minutes}\n"
            ))
        };
        let usual = from_manifest(&manifest(AGENT), &inputs(), Family::Intel).unwrap();
        assert_eq!(usual.screen_off_minutes, 10);
        for minutes in [0u8, 1, 9, 10, 45, 60] {
            let s = from_manifest(&with(&minutes.to_string()), &inputs(), Family::Intel).unwrap();
            assert_eq!(s.screen_off_minutes, minutes);
            let text = render(&s);
            assert!(text.contains(&format!("\nscreen-off-minutes {minutes}\n")));
            assert_eq!(parse(&text).unwrap(), s);
        }
        // Settings from before this existed (an older installer, or an
        // older Muxtra handing over to an update) do not have the line:
        // the screen then turns off after the usual 10 minutes.
        let text = render(&usual);
        let old = text.replace("screen-off-minutes 10\n", "");
        assert!(!old.contains("screen-off"));
        assert_eq!(parse(&old).unwrap(), usual);
        let never = from_manifest(&with("0"), &inputs(), Family::Intel).unwrap();
        let old = render(&never).replace("screen-off-minutes 0\n", "");
        assert_eq!(parse(&old).unwrap().screen_off_minutes, 10);
        // Only 0 to 60 in plain digits, as the first start reads it.
        for bad in [
            "61", "600", "-1", "+5", "010", "00", "ten", "", "1 0", "5.5",
        ] {
            let broken = text.replace(
                "screen-off-minutes 10\n",
                &format!("screen-off-minutes {bad}\n"),
            );
            assert!(parse(&broken).is_err(), "{bad:?}");
        }
        let mut too_long = usual.clone();
        too_long.screen_off_minutes = 61;
        assert!(check(&too_long).unwrap_err().contains("60 at most"));
        assert_eq!(Settings::default().screen_off_minutes, 10);
        // A manifest made in code with a time that cannot be is refused in
        // plain words, not passed on.
        let mut m = manifest(AGENT);
        m.hardware.screen_off_minutes = 90;
        let err = from_manifest(&m, &inputs(), Family::Intel).unwrap_err().0;
        assert!(err.contains("hardware.screen_off_minutes is 90"), "{err}");
        // The first start and an update's handoff use the same pattern.
        let pattern = "^([0-9]|[1-5][0-9]|60)$";
        assert!(SETUP_SH.contains(&format!("\"$value\" '{pattern}'")));
        assert!(crate::MUXTRA_SLOT.contains(&format!("=~ {pattern} ]] || screen=10")));
        assert!(SETUP_SH.contains("\nSCREEN_OFF_MINUTES=10\n"));
    }

    #[test]
    fn sleep_on_lid_close_comes_through() {
        let usual = from_manifest(&manifest(AGENT), &inputs(), Family::Intel).unwrap();
        assert!(!usual.sleep_on_lid_close);
        let text = render(&usual);
        assert!(text.contains("\nsleep-on-lid-close no\n"));
        assert_eq!(parse(&text).unwrap(), usual);
        let sleepy = manifest(&format!("{AGENT}\n[hardware]\nsleep_on_lid_close = true\n"));
        let s = from_manifest(&sleepy, &inputs(), Family::Intel).unwrap();
        assert!(s.sleep_on_lid_close);
        let on = render(&s);
        assert!(on.contains("\nsleep-on-lid-close yes\n"));
        assert_eq!(parse(&on).unwrap(), s);
        // Settings from before this existed (an older installer, or an
        // older Muxtra handing over to an update) do not have the line:
        // closing the lid then does nothing.
        let old = on.replace("sleep-on-lid-close yes\n", "");
        assert!(!old.contains("lid"));
        assert!(!parse(&old).unwrap().sleep_on_lid_close);
        assert!(!Settings::default().sleep_on_lid_close);
        // Only yes or no, as the first start reads it.
        for bad in ["true", "1", "", "Yes", "yes no"] {
            let broken = on.replace(
                "sleep-on-lid-close yes\n",
                &format!("sleep-on-lid-close {bad}\n"),
            );
            assert!(parse(&broken).is_err(), "{bad:?}");
        }
        // The first start starts from "no", and an update's handoff only
        // says yes when the running system asks for sleep.
        assert!(SETUP_SH.contains("\nSLEEP_ON_LID_CLOSE=no\n"));
        assert!(crate::MUXTRA_SLOT.contains("echo \"sleep-on-lid-close $lid\""));
        assert!(crate::MUXTRA_SLOT.contains(
            "grep -qx 'HandleLidSwitch=suspend' /etc/systemd/logind.conf.d/muxtra-lid.conf"
        ));
        // A custom build and a ready-made image's first start write the
        // same logind drop-in.
        for script in [SETUP_SH, crate::BUILDER_SH] {
            assert!(script.contains("/etc/systemd/logind.conf.d"));
            assert!(script.contains("muxtra-lid.conf"));
            for line in [
                "HandleLidSwitch=$lid",
                "HandleLidSwitchExternalPower=$lid",
                "HandleLidSwitchDocked=ignore",
            ] {
                assert!(script.contains(line), "{line}");
            }
        }
    }

    #[test]
    fn model_options_and_wl() {
        let imac = from_manifest(&manifest(AGENT), &inputs(), Family::Intel).unwrap();
        assert!(imac.wl);
        let blade = from_manifest(
            &manifest(&AGENT.replace("iMac14,4", "MacBookPro16,1")),
            &inputs(),
            Family::T2,
        )
        .unwrap();
        // The T2 image has t2linux's options already; only the model's own
        // are added.
        assert_eq!(
            blade.kernel_args,
            [
                "module_blacklist=intel_lpss_pci,intel_lpss_acpi",
                "cfg80211.ieee80211_regdom=US"
            ]
        );
    }

    #[test]
    fn what_the_ready_made_image_cannot_do() {
        let err = |text: &str| {
            from_manifest(&manifest(text), &inputs(), Family::Intel)
                .unwrap_err()
                .0
        };
        assert!(err(&AGENT.replace("\"node\"", "\"node@24\"")).contains("Node.js 26"));
        assert!(
            err(&AGENT.replace("\"tailscale\"]", "\"tailscale\", \"netbird\"]"))
                .contains("netbird")
        );
        let mut no_keys = inputs();
        no_keys.ssh_keys.clear();
        assert!(
            from_manifest(&manifest(AGENT), &no_keys, Family::Intel)
                .unwrap_err()
                .0
                .contains("no keys")
        );
    }

    #[test]
    fn bad_files_are_refused() {
        let good = render(&from_manifest(&manifest(AGENT), &inputs(), Family::Intel).unwrap());
        assert!(parse("hello\nend\n").is_err());
        assert!(parse(&good.replace("end\n", "")).is_err());
        for (from, to) in [
            ("user me", "user root"),
            ("user me", "user ../x"),
            ("name agent-box", "name a b"),
            ("agent codex", "agent rm"),
            ("tool git", "tool $(x)"),
            ("start ssh", "start -x"),
            ("locked bootloader,kernel,ssh", "locked everything"),
        ] {
            assert!(parse(&good.replace(from, to)).is_err(), "{to}");
        }
        assert!(!is_kernel_arg("video=eDP-1:1440x900"));
        assert!(!is_kernel_arg("init=/bin/sh"));
        assert!(!is_kernel_arg("a;b"));
        assert!(is_kernel_arg(
            "module_blacklist=intel_lpss_pci,intel_lpss_acpi"
        ));
    }

    #[test]
    fn placeholder_is_found_and_filled() {
        let mut esp = vec![0u8; 512 * 1024];
        let at = 128 * 1024;
        esp[at..at + SLOT_BYTES].copy_from_slice(&placeholder(Family::T2));
        assert_eq!(find_placeholder(&esp), Some((at, Family::T2)));
        assert!(placeholder(Family::Intel).starts_with(b"muxtra-setup-placeholder 1 intel\n"));
        // A placeholder that was already written to is not one any more.
        esp[at + 100] = b'x';
        assert_eq!(find_placeholder(&esp), None);
        // Settings written there still say which family the image is for.
        let s = from_manifest(&manifest(AGENT), &inputs(), Family::Intel).unwrap();
        esp[at..at + SLOT_BYTES].copy_from_slice(&fill(&render(&s)).unwrap());
        assert_eq!(find_placeholder(&esp), Some((at, Family::Intel)));
        assert!(fill(&"x".repeat(SLOT_BYTES)).is_err());
        assert_eq!(
            unbase64(&crate::base64(b"Cafe Wi-Fi.psk")).unwrap(),
            b"Cafe Wi-Fi.psk"
        );
    }

    #[test]
    fn the_first_start_script_knows_every_key() {
        for key in [
            "name",
            "user",
            "password",
            "sudo-password",
            "key",
            "login-key",
            "wifi",
            "agent",
            "tool",
            "start",
            "tailscale-server",
            "kernel-args",
            "locked",
            "ssh",
            "ethernet",
            "thunderbolt",
            "wifi-on",
            "bluetooth",
            "wifi-power-save",
            "screen-off-minutes",
            "sleep-on-lid-close",
            "wl",
        ] {
            assert!(
                SETUP_SH.contains(&format!("    {key})")),
                "muxtra-setup never reads {key}"
            );
        }
        assert!(SETUP_SH.contains(&format!("HEADER=\"{HEADER}\"")));
        assert!(SETUP_SH.contains("muxtra-setup-placeholder 1"));
    }
}
