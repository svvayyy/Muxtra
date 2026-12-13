//! Turns a manifest into what the hidden builder VM needs: a `config.sh`
//! with every setting, and cloud-init files that run `builder.sh` with it.
//!
//! Nothing here touches the disk, the network, or a VM. `muxtra build` in
//! the CLI does that. Keeping this part pure makes it easy to test.

use muxtra_manifest::{Agent, Manifest, Network, Remote};
use std::fmt;

pub mod agents;
pub mod apple_firmware;
pub mod check;
pub mod disk;
pub mod hardware;
pub mod locks;
pub mod next_to_macos;
pub mod setup;
pub mod slots;
pub mod tailscale;
pub mod wifi;

/// The script that runs inside the builder VM.
pub const BUILDER_SH: &str = include_str!("../assets/builder.sh");

/// The Mac's own tool for its two system slots, installed by the builder
/// as /usr/sbin/muxtra-slot.
pub const MUXTRA_SLOT: &str = include_str!("../assets/muxtra-slot");

/// QEMU `-smbios` value that gives a virtual Mac a serial console, which
/// `muxtra check` reads. Images have none of their own: on a real Mac the
/// serial port is wired to Bluetooth. systemd-boot appends this SMBIOS
/// string to the kernel command line, so only virtual Macs get it. QEMU
/// reads a doubled comma as one comma inside a value.
pub const VM_SERIAL_CONSOLE: &str =
    "type=11,value=io.systemd.boot.kernel-cmdline-extra=console=ttyS0,,115200";

/// Size of each system slot (A and B) on the disk image.
pub const ROOT_SIZE: &str = "4G";

/// Size of the whole disk image. The home partition gets whatever is left.
/// The file is sparse, so it only uses the space actually written.
pub const IMAGE_BYTES: u64 = 10 * 1024 * 1024 * 1024;

/// The Node.js major version `"node"` means: the current LTS.
pub const NODE_LTS: u32 = 26;

/// Oldest Node.js major version NodeSource still publishes.
pub const NODE_OLDEST: u32 = 20;

/// Packages every Muxtra system gets.
const BASE_PACKAGES: &[&str] = &[
    "systemd-sysv",
    "udev",
    "dbus",
    "kmod",
    "iproute2",
    "iputils-ping",
    // Debian's usual kernel settings. Among them: ping works for every
    // user (net.ipv4.ping_group_range), since Debian's ping no longer has
    // the raw-socket capability. Normally pulled in as a recommendation,
    // which minimal builds skip.
    "linux-sysctl-defaults",
    "ca-certificates",
    "curl",
    "gnupg",
    "less",
    "nano",
    "sudo",
    "linux-image-amd64",
    "initramfs-tools",
    // fsck for the ext4 partitions at boot, and for muxtra-slot updates.
    "e2fsprogs",
    // sfdisk, to name partitions made by an install from macOS.
    "fdisk",
    "systemd-resolved",
    "avahi-daemon",
    "libnss-mdns",
];

/// Everything the builder needs, ready to hand over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Settings for builder.sh, as shell variables.
    pub config_sh: String,
    /// Debian packages installed in the first pass.
    pub packages: Vec<String>,
    /// Node.js major version, if Node is wanted.
    pub node_major: Option<u32>,
    /// What step 4 says it is adding, for people to read.
    pub modules_label: String,
}

/// Why a manifest cannot be built (yet).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanError(pub String);

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PlanError {}

/// Things `muxtra build` works out before planning.
#[derive(Debug, Clone, Default)]
pub struct Inputs {
    /// Public SSH keys, one per entry, already read from disk.
    pub ssh_keys: Vec<String>,
    /// SHA-512 crypt hash from muxtra.secrets, when a password is set.
    pub password_hash: Option<String>,
    /// Saved Wi-Fi networks from muxtra.secrets.
    pub wifi: Vec<wifi::Network>,
    /// Two-letter country for Wi-Fi rules (like "US"), from the Mac running
    /// the build. Some Broadcom chips only connect once it is set.
    pub wifi_country: Option<String>,
    /// Save logs to the boot partition every minute, for debugging on
    /// Macs that cannot be reached over the network yet.
    pub debug_logs: bool,
    /// Fingerprint of Apple's Wi-Fi firmware, packed for the builder, when
    /// `muxtra firmware` has copied it (T2 Macs need it).
    pub apple_firmware: Option<String>,
}

/// Works out every setting for the builder.
pub fn plan(manifest: &Manifest, inputs: &Inputs) -> Result<Plan, PlanError> {
    plan_with(manifest, inputs, None)
}

/// The settings for a ready-made image for a whole family of Macs: the
/// agent starter's modules, every family member's firmware and drivers,
/// and no user, keys, name or Wi-Fi (the first start sets those up from
/// the settings the installer writes; see [`setup`]).
pub fn plan_family(family: setup::Family, version: &str) -> Plan {
    const AGENT: &str = include_str!("../../../starters/agent.toml");
    let model = match family {
        setup::Family::Intel => "MacBookPro13,3",
        setup::Family::T2 => "MacBookPro16,1",
    };
    let manifest = Manifest::parse(&AGENT.replace("iMac14,4", model))
        .expect("the agent starter is a valid manifest");
    plan_with(&manifest, &Inputs::default(), Some((family, version)))
        .expect("the agent starter always plans")
}

fn plan_with(
    manifest: &Manifest,
    inputs: &Inputs,
    family: Option<(setup::Family, &str)>,
) -> Result<Plan, PlanError> {
    let remote = &manifest.modules.remote;
    let network = &manifest.modules.network;
    let has = |r: Remote| remote.contains(&r);

    for r in remote {
        if matches!(
            r,
            Remote::Netbird | Remote::Zerotier | Remote::Cloudflared | Remote::Ngrok
        ) {
            return Err(PlanError(format!(
                "\"{}\" in modules.remote cannot be built yet. Remove it for now, or use \"tailscale\" or \"wireguard\".",
                remote_name(*r)
            )));
        }
    }
    if family.is_none() && manifest.user.password && inputs.password_hash.is_none() {
        return Err(PlanError(
            "muxtra.toml says there is a password, but muxtra.secrets has none. Run `muxtra passwd` to set it again, or `muxtra passwd --remove`.".to_string(),
        ));
    }
    let t2 = hardware::is_t2(&manifest.system.mac);
    if family.is_none() && t2 && network.contains(&Network::Wifi) && inputs.apple_firmware.is_none()
    {
        let model = hardware::lookup(&manifest.system.mac).map_or("This Mac", |m| m.name);
        return Err(PlanError(format!(
            "Wi-Fi on this Mac ({model}) needs Apple's firmware, which only its macOS has. While it still runs macOS, run `muxtra firmware --from <that Mac>`, then build again."
        )));
    }
    if family.is_none() && has(Remote::Ssh) && inputs.ssh_keys.is_empty() {
        return Err(PlanError(
            "SSH is on but there are no keys to let you in.".to_string(),
        ));
    }

    let mut packages: Vec<String> = BASE_PACKAGES.iter().map(|p| p.to_string()).collect();
    let mut add = |p: &str| {
        if !packages.iter().any(|x| x == p) {
            packages.push(p.to_string());
        }
    };
    if network.contains(&Network::Wifi) {
        add("iwd");
        add("wireless-regdb");
        add("iw");
    }
    if has(Remote::Ssh) {
        add("openssh-server");
    }
    if manifest.hardware.bluetooth || family.is_some() {
        // Ready-made images carry it, off unless the settings turn it on.
        add("bluez");
    }
    if has(Remote::Mosh) {
        add("mosh");
    }
    if has(Remote::Wireguard) {
        add("wireguard-tools");
    }
    let agents = &manifest.modules.agents;
    if !agents.is_empty() {
        // The official installers download over HTTPS.
        add("curl");
        add("ca-certificates");
    }
    if agents.contains(&Agent::Codex) {
        // Codex runs the commands it suggests in a bubblewrap sandbox.
        add("bubblewrap");
    }

    let mut node_major = None;
    for tool in &manifest.modules.tools {
        if let Some(major) = node_version(tool)? {
            node_major = Some(major);
        } else if is_package_name(tool) {
            add(tool);
        } else {
            return Err(PlanError(format!(
                "\"{tool}\" in modules.tools is not a Debian package name. Use names like \"git\", \"ripgrep\" or \"node@24\"."
            )));
        }
    }

    let start: Vec<String> = manifest
        .boot
        .start
        .iter()
        .map(|s| match s.as_str() {
            // Debian calls the OpenSSH server unit "ssh".
            "sshd" => "ssh".to_string(),
            other => other.to_string(),
        })
        .collect();

    let mut label: Vec<String> = remote.iter().map(|r| remote_name(*r).to_string()).collect();
    label.extend(manifest.modules.tools.iter().cloned());
    if family.is_some() {
        // Claude Code may not be shared: the first start downloads it.
        label.push("Codex (Claude Code comes at the first start)".to_string());
    } else {
        label.extend(manifest.modules.agents.iter().map(|a| a.name().to_string()));
    }
    let modules_label = if label.is_empty() {
        "none".to_string()
    } else {
        label.join(", ")
    };

    let flag = |on: bool| if on { "1" } else { "0" };
    let tailscale_server = manifest
        .tailscale
        .as_ref()
        .and_then(|t| t.server.clone())
        .unwrap_or_default();

    let mut config =
        String::from("# Written by muxtra build from muxtra.toml. Read by builder.sh.\n");
    let mut var = |name: &str, value: &str| {
        config.push_str(&format!("{name}={}\n", quote(value)));
    };
    var("FAMILY", family.map_or("", |(f, _)| f.id()));
    var("IMAGE_VERSION", family.map_or("", |(_, v)| v));
    var("DEBIAN", &manifest.base.debian);
    var(
        "HOST_NAME",
        if family.is_some() {
            "muxtra"
        } else {
            &manifest.system.name
        },
    );
    var("MAC_MODEL", &manifest.system.mac);
    var(
        "USER_NAME",
        if family.is_some() {
            ""
        } else {
            &manifest.user.name
        },
    );
    var(
        "PASSWORD_HASH",
        inputs.password_hash.as_deref().unwrap_or(""),
    );
    var("SUDO_PASSWORD", flag(manifest.user.sudo_password));
    var("ROOT_SIZE", ROOT_SIZE);
    var(
        "NODE_MAJOR",
        &node_major.map(|m| m.to_string()).unwrap_or_default(),
    );
    var("WITH_SSH", flag(has(Remote::Ssh)));
    var("WITH_TAILSCALE", flag(has(Remote::Tailscale)));
    var("WITH_ETHERNET", flag(network.contains(&Network::Ethernet)));
    var(
        "WITH_THUNDERBOLT",
        flag(network.contains(&Network::Thunderbolt)),
    );
    var("TAILSCALE_SERVER", &tailscale_server);
    var("WITH_BLUETOOTH", flag(manifest.hardware.bluetooth));
    var("WIFI_POWER_SAVE", flag(manifest.hardware.wifi_power_save));
    var(
        "SCREEN_OFF_MINUTES",
        &manifest.hardware.screen_off_minutes.to_string(),
    );
    var(
        "SLEEP_ON_LID_CLOSE",
        flag(manifest.hardware.sleep_on_lid_close),
    );
    var("MODULE_LABEL", &modules_label);
    config.push_str(&format!("SSH_KEYS=({})\n", quote_list(&inputs.ssh_keys)));
    config.push_str(&format!("START=({})\n", quote_list(&start)));
    let locked: Vec<String> = manifest
        .boot
        .locked
        .iter()
        .map(|l| l.id().to_string())
        .collect();
    config.push_str(&format!("LOCKED=({})\n", quote_list(&locked)));
    config.push_str(&format!("PACKAGES=({})\n", quote_list(&packages)));
    let agent_ids: Vec<String> = manifest
        .modules
        .agents
        .iter()
        .map(|a| a.id().to_string())
        .collect();
    config.push_str(&format!("AGENTS=({})\n", quote_list(&agent_ids)));
    let hw_packages: Vec<String> = match family {
        Some((f, _)) => setup::family_packages(f),
        None => hardware::packages(&manifest.system.mac),
    }
    .into_iter()
    .map(str::to_string)
    .collect();
    let early: Vec<String> = match family {
        Some((f, _)) => setup::family_early_modules(f),
        None => hardware::early_modules(&manifest.system.mac).to_vec(),
    }
    .iter()
    .map(|m| m.to_string())
    .collect();
    config.push_str(&format!("HW_PACKAGES=({})\n", quote_list(&hw_packages)));
    let t2 = hardware::is_t2(&manifest.system.mac);
    config.push_str(&format!("WITH_T2BCE={}\n", quote(flag(t2))));
    if t2 {
        config.push_str(&format!("T2BCE_COMMIT={}\n", quote(hardware::T2BCE_COMMIT)));
        config.push_str(&format!("T2BCE_SHA256={}\n", quote(hardware::T2BCE_SHA256)));
    }
    let kernel_args = match family {
        Some((f, _)) => setup::family_kernel_args(f),
        None => hardware::kernel_args(&manifest.system.mac),
    }
    .join(" ");
    config.push_str(&format!("KERNEL_ARGS={}\n", quote(&kernel_args)));
    config.push_str(&format!(
        "APPLE_FIRMWARE={}\n",
        quote(inputs.apple_firmware.as_deref().unwrap_or(""))
    ));
    config.push_str(&format!("EARLY_MODULES=({})\n", quote_list(&early)));
    let with_wifi = network.contains(&Network::Wifi);
    let wifi_files: Vec<String> = if with_wifi {
        inputs
            .wifi
            .iter()
            .map(|n| wifi::iwd_file(&n.ssid))
            .collect()
    } else {
        Vec::new()
    };
    let wifi_configs: Vec<String> = if with_wifi {
        inputs.wifi.iter().map(wifi::iwd_config).collect()
    } else {
        Vec::new()
    };
    config.push_str(&format!("WITH_WIFI={}\n", quote(flag(with_wifi))));
    let country = inputs
        .wifi_country
        .as_deref()
        .filter(|_| family.is_none())
        .filter(|c| c.len() == 2 && c.chars().all(|ch| ch.is_ascii_uppercase()))
        .unwrap_or("");
    config.push_str(&format!("WIFI_COUNTRY={}\n", quote(country)));
    config.push_str(&format!("DEBUG_LOGS={}\n", quote(flag(inputs.debug_logs))));
    config.push_str(&format!("WIFI_FILES=({})\n", quote_list(&wifi_files)));
    config.push_str(&format!("WIFI_CONFIGS=({})\n", quote_list(&wifi_configs)));

    Ok(Plan {
        config_sh: config,
        packages,
        node_major,
        modules_label,
    })
}

/// Changes whenever a build would come out different: the settings, the
/// builder script, or the image size. `muxtra check` compares it with the
/// one saved next to the last image to know when to rebuild.
pub fn fingerprint(plan: &Plan) -> String {
    // FNV-1a, 64 bit. Only used to notice changes, not for security.
    let mut hash: u64 = 0xcbf29ce484222325;
    for part in [
        plan.config_sh.as_bytes(),
        BUILDER_SH.as_bytes(),
        MUXTRA_SLOT.as_bytes(),
        setup::SETUP_SH.as_bytes(),
        &IMAGE_BYTES.to_le_bytes(),
    ] {
        for byte in part {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

/// `node` means the current LTS. `node@24` pins a major version.
pub(crate) fn node_version(tool: &str) -> Result<Option<u32>, PlanError> {
    if tool == "node" || tool == "nodejs" {
        return Ok(Some(NODE_LTS));
    }
    let Some(version) = tool.strip_prefix("node@") else {
        return Ok(None);
    };
    match version.parse::<u32>() {
        Ok(major) if (NODE_OLDEST..=NODE_LTS + 1).contains(&major) => Ok(Some(major)),
        _ => Err(PlanError(format!(
            "\"{tool}\" is not a Node.js version Muxtra can install. Use \"node\" for the current LTS ({NODE_LTS}), or a major version from {NODE_OLDEST} to {}, like \"node@24\".",
            NODE_LTS + 1
        ))),
    }
}

/// Debian package names: lowercase letters, digits, and `+ - .`, starting
/// with a letter or digit, at least two characters.
pub(crate) fn is_package_name(name: &str) -> bool {
    name.len() >= 2
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "+-.".contains(c))
}

pub(crate) fn remote_name(remote: Remote) -> &'static str {
    match remote {
        Remote::Ssh => "ssh",
        Remote::Mosh => "mosh",
        Remote::Tailscale => "tailscale",
        Remote::Netbird => "netbird",
        Remote::Zerotier => "zerotier",
        Remote::Wireguard => "wireguard",
        Remote::Cloudflared => "cloudflared",
        Remote::Ngrok => "ngrok",
    }
}

/// Quotes a value for a POSIX shell: single quotes, with any single quote
/// inside written as '\''.
pub fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

fn quote_list(items: &[String]) -> String {
    items.iter().map(|i| quote(i)).collect::<Vec<_>>().join(" ")
}

/// cloud-init `user-data` that writes the scripts and runs the build,
/// then powers the builder off. The result goes to the serial console as
/// `MUXTRA-RESULT <exit code>`.
pub fn user_data(config_sh: &str) -> String {
    format!(
        r#"#cloud-config
write_files:
  - path: /root/muxtra/builder.sh
    permissions: "0755"
    encoding: b64
    content: {}
  - path: /root/muxtra/config.sh
    permissions: "0600"
    encoding: b64
    content: {}
  - path: /root/muxtra/muxtra-slot
    permissions: "0755"
    encoding: b64
    content: {}
  - path: /root/muxtra/muxtra-setup
    permissions: "0755"
    encoding: b64
    content: {}
runcmd:
  - [bash, -c, "/root/muxtra/builder.sh 2>&1 | tee /dev/console; echo MUXTRA-RESULT ${{PIPESTATUS[0]}} > /dev/console; sync; poweroff"]
"#,
        base64(BUILDER_SH.as_bytes()),
        base64(config_sh.as_bytes()),
        base64(MUXTRA_SLOT.as_bytes()),
        base64(setup::SETUP_SH.as_bytes())
    )
}

/// cloud-init `meta-data`. A fresh instance id makes cloud-init run every time.
pub fn meta_data(instance: &str) -> String {
    format!("instance-id: muxtra-build-{instance}\nlocal-hostname: muxtra-builder\n")
}

/// What the builder said on its serial console.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    /// The latest step: (number, total, description).
    pub step: Option<(u32, u32, String)>,
    /// Exit code of builder.sh, once it finished.
    pub result: Option<i32>,
    /// Size of the finished system in MB.
    pub size_mb: Option<u64>,
}

/// Reads progress markers out of the builder's console log.
pub fn read_progress(console: &str) -> Progress {
    let mut progress = Progress::default();
    for line in console.lines() {
        let line = line.trim_end_matches('\r');
        // cloud-init also echoes lines with a "[ time] cloud-init[pid]: " prefix.
        let line = match line.find("MUXTRA-") {
            Some(at) => &line[at..],
            None => continue,
        };
        if let Some(rest) = line.strip_prefix("MUXTRA-STEP ") {
            let Some((counts, text)) = rest.split_once(' ') else {
                continue;
            };
            let Some((n, total)) = counts.split_once('/') else {
                continue;
            };
            if let (Ok(n), Ok(total)) = (n.parse(), total.parse()) {
                progress.step = Some((n, total, text.trim().to_string()));
            }
        } else if let Some(rest) = line.strip_prefix("MUXTRA-RESULT ") {
            progress.result = rest.trim().parse().ok();
        } else if let Some(rest) = line.strip_prefix("MUXTRA-SIZE ") {
            progress.size_mb = rest.trim().parse().ok();
        }
    }
    progress
}

/// Lines from a failed build worth showing a person: the builder's own
/// output, without boot noise or cloud-init prefixes, last ones first kept.
pub fn failure_excerpt(console: &str, max_lines: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut in_build = false;
    for raw in console.lines() {
        let line = raw.trim_end_matches('\r');
        let line = match line.find("]: ") {
            Some(at) if line.contains("cloud-init[") => &line[at + 3..],
            _ => line,
        };
        if line.contains("MUXTRA-STEP 1/") {
            in_build = true;
        }
        if !in_build || line.starts_with('[') || line.trim().is_empty() {
            continue;
        }
        if line.starts_with("MUXTRA-RESULT") {
            break;
        }
        if lines.last().map(String::as_str) != Some(line) {
            lines.push(line.to_string());
        }
    }
    let skip = lines.len().saturating_sub(max_lines);
    lines.split_off(skip)
}

/// Standard base64, for cloud-init `encoding: b64`.
pub fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const AGENT: &str = include_str!("../../../starters/agent.toml");
    const BASE: &str = include_str!("../../../starters/base.toml");
    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample test@example";

    fn inputs() -> Inputs {
        Inputs {
            ssh_keys: vec![KEY.to_string()],
            password_hash: None,
            ..Default::default()
        }
    }

    fn manifest(text: &str) -> Manifest {
        Manifest::parse(text).expect("valid manifest")
    }

    #[test]
    fn agent_box_plan() {
        let p = plan(&manifest(AGENT), &inputs()).unwrap();
        assert_eq!(p.node_major, Some(NODE_LTS));
        for pkg in ["openssh-server", "mosh", "git", "iwd", "linux-image-amd64"] {
            assert!(p.packages.iter().any(|x| x == pkg), "missing {pkg}");
        }
        // Node comes from NodeSource, not as a Debian package.
        assert!(!p.packages.iter().any(|x| x == "node" || x == "nodejs"));
        assert!(p.config_sh.contains("HOST_NAME='agent-box'\n"));
        assert!(p.config_sh.contains("WITH_TAILSCALE='1'\n"));
        assert!(p.config_sh.contains("NODE_MAJOR='26'\n"));
        assert!(
            p.config_sh.contains("START=('ssh' 'tailscaled')\n"),
            "{}",
            p.config_sh
        );
        assert!(p.config_sh.contains(&format!("SSH_KEYS=('{KEY}')\n")));
        assert_eq!(
            p.modules_label,
            "ssh, mosh, tailscale, git, node, Claude Code, Codex"
        );
    }

    #[test]
    fn agent_starter_installs_both_agents() {
        let m = Manifest::parse(AGENT).unwrap();
        let p = plan(
            &m,
            &Inputs {
                ssh_keys: vec!["ssh-ed25519 AAAA test".into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            p.config_sh.contains("AGENTS=('claude-code' 'codex')"),
            "{}",
            p.config_sh
        );
        assert!(p.config_sh.contains("'bubblewrap'"));
        assert!(
            p.modules_label.ends_with("Claude Code, Codex"),
            "{}",
            p.modules_label
        );
    }

    #[test]
    fn t2_macs_get_t2bce_kernel_options_and_need_apple_firmware() {
        let m = manifest(&AGENT.replace("iMac14,4", "MacBookPro16,1"));
        let err = plan(&m, &inputs()).unwrap_err().to_string();
        assert!(err.contains("muxtra firmware --from"), "{err}");
        let p = plan(
            &m,
            &Inputs {
                apple_firmware: Some("0123abcd".into()),
                ..inputs()
            },
        )
        .unwrap();
        assert!(p.config_sh.contains("WITH_T2BCE='1'\n"));
        assert!(p.config_sh.contains("T2BCE_SHA256="));
        assert!(
            p.config_sh
                .contains("KERNEL_ARGS='intel_iommu=on iommu=pt pcie_ports=compat module_blacklist=intel_lpss_pci,intel_lpss_acpi'\n")
        );
        assert!(p.config_sh.contains("APPLE_FIRMWARE='0123abcd'\n"));
        // Other Macs get none of it.
        let p = plan(&manifest(AGENT), &inputs()).unwrap();
        assert!(p.config_sh.contains("WITH_T2BCE='0'\n"));
        assert!(p.config_sh.contains("KERNEL_ARGS=''\n"));
    }

    #[test]
    fn base_plan_is_small() {
        let p = plan(&manifest(BASE), &inputs()).unwrap();
        assert_eq!(p.node_major, None);
        assert!(!p.packages.iter().any(|x| x == "mosh"));
        assert!(p.config_sh.contains("WITH_TAILSCALE='0'\n"));
        assert!(p.config_sh.contains("NODE_MAJOR=''\n"));
    }

    #[test]
    fn node_versions() {
        assert_eq!(node_version("node").unwrap(), Some(NODE_LTS));
        assert_eq!(node_version("node@24").unwrap(), Some(24));
        assert_eq!(node_version("git").unwrap(), None);
        assert!(node_version("node@12").is_err());
        assert!(node_version("node@latest").is_err());
    }

    #[test]
    fn tools_are_package_names() {
        let text = AGENT.replace(
            "tools   = [\"git\", \"node\"]",
            "tools   = [\"git\", \"ripgrep\", \"g++\"]",
        );
        let p = plan(&manifest(&text), &inputs()).unwrap();
        assert!(p.packages.iter().any(|x| x == "ripgrep"));
        assert!(p.packages.iter().any(|x| x == "g++"));
        let bad = AGENT.replace("\"git\", \"node\"", "\"git\", \"rm -rf /\"");
        let err = plan(&manifest(&bad), &inputs()).unwrap_err();
        assert!(err.0.contains("not a Debian package name"), "{err}");
    }

    #[test]
    fn unbuildable_modules_say_so() {
        let text = AGENT.replace("\"tailscale\"]", "\"tailscale\", \"netbird\"]");
        let err = plan(&manifest(&text), &inputs()).unwrap_err();
        assert!(
            err.0.contains("netbird") && err.0.contains("cannot be built yet"),
            "{err}"
        );
    }

    #[test]
    fn password_needs_a_hash() {
        let text = AGENT.replace("password = false", "password = true");
        let err = plan(&manifest(&text), &inputs()).unwrap_err();
        assert!(err.0.contains("muxtra passwd"), "{err}");
        let with_hash = Inputs {
            password_hash: Some("$6$salt$hash".into()),
            ..inputs()
        };
        let p = plan(&manifest(&text), &with_hash).unwrap();
        assert!(p.config_sh.contains("PASSWORD_HASH='$6$salt$hash'\n"));
    }

    #[test]
    fn fingerprint_follows_the_settings() {
        let a = plan(&manifest(AGENT), &inputs()).unwrap();
        let b = plan(&manifest(BASE), &inputs()).unwrap();
        assert_eq!(fingerprint(&a), fingerprint(&a.clone()));
        assert_ne!(fingerprint(&a), fingerprint(&b));
        let other_key = Inputs {
            ssh_keys: vec!["ssh-ed25519 AAAA other".into()],
            ..inputs()
        };
        assert_ne!(
            fingerprint(&a),
            fingerprint(&plan(&manifest(AGENT), &other_key).unwrap())
        );
    }

    #[test]
    fn quoting_is_safe() {
        assert_eq!(quote("plain"), "'plain'");
        assert_eq!(quote("it's"), r"'it'\''s'");
        assert_eq!(quote("$(rm -rf /)"), "'$(rm -rf /)'");
    }

    #[test]
    fn base64_matches_known_values() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn user_data_carries_the_scripts() {
        let ud = user_data("HOST_NAME='x'\n");
        assert!(ud.starts_with("#cloud-config\n"));
        assert!(ud.contains(&base64(BUILDER_SH.as_bytes())));
        assert!(ud.contains(&base64(b"HOST_NAME='x'\n")));
        assert!(ud.contains(&base64(MUXTRA_SLOT.as_bytes())));
        assert!(ud.contains("MUXTRA-RESULT ${PIPESTATUS[0]}"));
    }

    #[test]
    fn progress_from_console() {
        let log = "boot noise\r\n\
            MUXTRA-STEP 1/7 Preparing the builder\r\n\
            [   43.8] cloud-init[593]: MUXTRA-STEP 3/7 Installing Debian trixie\r\n\
            MUXTRA-SIZE 1008\r\n\
            MUXTRA-RESULT 0\r\n";
        let p = read_progress(log);
        assert_eq!(p.step, Some((3, 7, "Installing Debian trixie".to_string())));
        assert_eq!(p.size_mb, Some(1008));
        assert_eq!(p.result, Some(0));
        assert_eq!(read_progress("nothing yet").result, None);
    }

    #[test]
    fn failure_excerpt_skips_noise() {
        let log = "[    1.0] kernel stuff\n\
            MUXTRA-STEP 1/7 Preparing the builder\n\
            [   46.2] cloud-init[593]: MUXTRA-STEP 1/7 Preparing the builder\n\
            [   47.0] EXT4-fs (vda2): unmounting\n\
            cp: not writing through dangling symlink\n\
            MUXTRA-RESULT 1\n\
            after the end\n";
        let lines = failure_excerpt(log, 10);
        assert_eq!(
            lines,
            [
                "MUXTRA-STEP 1/7 Preparing the builder",
                "cp: not writing through dangling symlink"
            ]
        );
    }

    #[test]
    fn real_macs_get_no_serial_console() {
        // On a real Mac, ttyS0 is the Bluetooth UART. Only VMs add it.
        let cmdline = BUILDER_SH
            .lines()
            .find(|l| l.starts_with("cmdline=\"root="))
            .expect("builder.sh sets the kernel command line");
        assert!(!cmdline.contains("ttyS"), "{cmdline}");
        assert!(VM_SERIAL_CONSOLE.ends_with("console=ttyS0,,115200"));
        // A single comma would end QEMU's value there, and QEMU refuses
        // to start.
        assert_eq!(VM_SERIAL_CONSOLE.matches(',').count(), 3);
        for script in [
            include_str!("../../../scripts/test-rollback.sh"),
            include_str!("../../../scripts/test-startup-disk.sh"),
            include_str!("../../../scripts/test-two-drives.sh"),
            include_str!("../../../scripts/test-unnamed-install.sh"),
            include_str!("../../../scripts/test-whole-drive.sh"),
            include_str!("../../../scripts/test-locks.sh"),
        ] {
            assert!(script.contains(&format!("serial_console=\"{VM_SERIAL_CONSOLE}\"")));
            assert!(script.contains("-smbios \"$serial_console\""));
        }
    }

    #[test]
    fn vm_tests_pick_the_accelerator_in_one_place() {
        // Every test script gets QEMU's accelerator and firmware from
        // vm-common.sh: hvf on an Intel Mac, kvm on Linux, tcg on Apple
        // silicon. A script that names one itself would emulate an Intel
        // processor on an Intel Mac, or try hvf where there is none.
        for (name, script) in [
            (
                "rollback",
                include_str!("../../../scripts/test-rollback.sh"),
            ),
            (
                "startup-disk",
                include_str!("../../../scripts/test-startup-disk.sh"),
            ),
            (
                "two-drives",
                include_str!("../../../scripts/test-two-drives.sh"),
            ),
            (
                "unnamed-install",
                include_str!("../../../scripts/test-unnamed-install.sh"),
            ),
            (
                "whole-drive",
                include_str!("../../../scripts/test-whole-drive.sh"),
            ),
            ("locks", include_str!("../../../scripts/test-locks.sh")),
            (
                "first-start",
                include_str!("../../../scripts/test-first-start.sh"),
            ),
            ("all-vm", include_str!("../../../scripts/test-all-vm.sh")),
        ] {
            assert!(script.contains("/vm-common.sh\""), "test-{name}.sh");
            for line in script.lines().filter(|l| l.contains("qemu-system-x86_64 ")) {
                assert!(
                    line.contains("\"${vm_accel[@]}\"") && !line.contains("-accel "),
                    "test-{name}.sh: {line}"
                );
            }
            assert!(!script.contains("edk2-"), "test-{name}.sh");
        }
        let common = include_str!("../../../scripts/vm-common.sh");
        for want in [
            "hvf | kvm) vm_accel=(-accel \"$want\" -cpu host)",
            "tcg) vm_accel=(-accel tcg -cpu max)",
            "sudo port install qemu",
        ] {
            assert!(common.contains(want), "{want}");
        }
    }

    #[test]
    fn wired_links_come_before_wifi() {
        // Lower metric wins. The same for IPv4 (DHCP) and IPv6 (router
        // advertisements), in each network file.
        for (file, metric) in [
            ("20-ethernet.network", 100),
            ("30-thunderbolt.network", 200),
            ("25-wireless.network", 600),
        ] {
            let start = BUILDER_SH
                .find(&format!("network/{file}\" <<'EOF'"))
                .unwrap_or_else(|| panic!("builder.sh writes {file}"));
            let body = &BUILDER_SH[start..];
            let body = &body[..body.find("\nEOF\n").unwrap()];
            for section in ["[DHCPv4]", "[IPv6AcceptRA]"] {
                let at = body
                    .find(section)
                    .unwrap_or_else(|| panic!("{file} has no {section}"));
                let next = body[at + 1..]
                    .find("\n[")
                    .map_or(body.len(), |n| at + 1 + n);
                assert!(
                    body[at..next].contains(&format!("\nRouteMetric={metric}\n"))
                        || body[at..next].ends_with(&format!("\nRouteMetric={metric}")),
                    "{file} {section}: {}",
                    &body[at..next]
                );
            }
        }
    }

    #[test]
    fn builder_script_markers_match_the_reader() {
        // The CLI reads these markers. Changing them in one place breaks the other.
        assert!(BUILDER_SH.contains("echo \"MUXTRA-STEP $1/$TOTAL_STEPS $2\""));
        assert!(BUILDER_SH.contains("echo \"MUXTRA-SIZE"));
        for var in [
            "DEBIAN",
            "HOST_NAME",
            "USER_NAME",
            "PASSWORD_HASH",
            "SUDO_PASSWORD",
            "ROOT_SIZE",
            "NODE_MAJOR",
            "WITH_SSH",
            "WITH_TAILSCALE",
            "WITH_ETHERNET",
            "WITH_THUNDERBOLT",
            "TAILSCALE_SERVER",
            "MODULE_LABEL",
            "SSH_KEYS",
            "START",
            "PACKAGES",
            "HW_PACKAGES",
            "EARLY_MODULES",
            "WITH_WIFI",
            "WIFI_FILES",
            "WIFI_CONFIGS",
            "WIFI_COUNTRY",
            "DEBUG_LOGS",
            "LOCKED",
            "WITH_BLUETOOTH",
            "WIFI_POWER_SAVE",
            "SCREEN_OFF_MINUTES",
            "SLEEP_ON_LID_CLOSE",
        ] {
            assert!(
                BUILDER_SH.contains(&format!("${var}"))
                    || BUILDER_SH.contains(&format!("${{{var}")),
                "builder.sh never reads {var}"
            );
        }
    }
}

#[cfg(test)]
mod country_tests {
    use super::*;

    #[test]
    fn wifi_country_and_debug_logs_reach_the_builder() {
        let m = Manifest::parse(include_str!("../../../starters/agent.toml")).unwrap();
        let mut inputs = Inputs {
            ssh_keys: vec!["ssh-ed25519 AAAA t".into()],
            wifi_country: Some("US".into()),
            debug_logs: true,
            ..Default::default()
        };
        let p = plan(&m, &inputs).unwrap();
        assert!(p.config_sh.contains("WIFI_COUNTRY='US'\n"));
        assert!(p.config_sh.contains("DEBUG_LOGS='1'\n"));
        assert!(p.packages.iter().any(|x| x == "iw"));
        // Ping works for every user, through Debian's usual kernel settings.
        assert!(p.packages.iter().any(|x| x == "linux-sysctl-defaults"));
        // Bluetooth is off and Wi-Fi does not doze, unless muxtra.toml says so.
        assert!(!p.packages.iter().any(|x| x == "bluez"));
        assert!(p.config_sh.contains("WITH_BLUETOOTH='0'\n"));
        assert!(p.config_sh.contains("WIFI_POWER_SAVE='0'\n"));
        // The screen turns off after 10 minutes with no typing, unless
        // muxtra.toml says another time, or 0 for never.
        assert!(p.config_sh.contains("SCREEN_OFF_MINUTES='10'\n"));
        for minutes in [0, 45] {
            let set = Manifest::parse(&format!(
                "{}\n[hardware]\nscreen_off_minutes = {minutes}\n",
                include_str!("../../../starters/agent.toml")
            ))
            .unwrap();
            assert!(
                plan(&set, &inputs)
                    .unwrap()
                    .config_sh
                    .contains(&format!("SCREEN_OFF_MINUTES='{minutes}'\n"))
            );
        }
        // Closing the lid does nothing unless muxtra.toml asks for sleep.
        assert!(p.config_sh.contains("SLEEP_ON_LID_CLOSE='0'\n"));
        let sleepy = Manifest::parse(&format!(
            "{}\n[hardware]\nsleep_on_lid_close = true\n",
            include_str!("../../../starters/agent.toml")
        ))
        .unwrap();
        assert!(
            plan(&sleepy, &inputs)
                .unwrap()
                .config_sh
                .contains("SLEEP_ON_LID_CLOSE='1'\n")
        );
        let on = Manifest::parse(&format!(
            "{}\n[hardware]\nbluetooth = true\nwifi_power_save = true\n",
            include_str!("../../../starters/agent.toml")
        ))
        .unwrap();
        let p_on = plan(&on, &inputs).unwrap();
        assert!(p_on.packages.iter().any(|x| x == "bluez"));
        assert!(p_on.config_sh.contains("WITH_BLUETOOTH='1'\n"));
        assert!(p_on.config_sh.contains("WIFI_POWER_SAVE='1'\n"));
        inputs.wifi_country = Some("usa; rm -rf /".into());
        assert!(
            plan(&m, &inputs)
                .unwrap()
                .config_sh
                .contains("WIFI_COUNTRY=''\n")
        );
    }
}
