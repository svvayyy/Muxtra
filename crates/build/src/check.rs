//! What `muxtra check` asks a booted system, and how it turns the answers
//! into a plain-English report.
//!
//! The probe script runs over SSH, inside the VM or on a real Mac, and
//! prints one `key<TAB>value` line per fact. Everything here is pure, so it
//! is tested without either.

use crate::Plan;
use muxtra_manifest::{Agent, Manifest, Network, Remote};
use std::collections::BTreeMap;

/// How one check came out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Pass,
    Fail,
    /// Cannot be tested in a VM. Only a real Mac can say.
    RealMac,
    /// Ready, but something has to be plugged in or saved to test it.
    Untested,
    /// Muxtra knows this part cannot work on this Mac model.
    Unsupported,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Pass => "pass",
            Status::Fail => "fail",
            Status::RealMac => "needs-real-mac",
            Status::Untested => "untested",
            Status::Unsupported => "unsupported",
        }
    }
}

/// One row of the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// Short label, like "Node".
    pub name: String,
    pub status: Status,
    /// What was found, in plain English.
    pub detail: String,
}

impl Check {
    fn new(name: &str, status: Status, detail: impl Into<String>) -> Check {
        Check {
            name: name.to_string(),
            status,
            detail: detail.into(),
        }
    }
}

/// Debian packages from `tools` (not Node, which comes from NodeSource).
fn tool_packages(manifest: &Manifest) -> Vec<String> {
    manifest
        .modules
        .tools
        .iter()
        .filter(|t| *t != "node" && *t != "nodejs" && !t.starts_with("node@"))
        .cloned()
        .collect()
}

/// Debian's unit name for a boot service.
fn unit(service: &str) -> &str {
    if service == "sshd" { "ssh" } else { service }
}

/// The script `muxtra check` runs over SSH, in the VM or on a real Mac.
pub fn probe_script(manifest: &Manifest) -> String {
    let mut s = String::from(
        "#!/bin/bash\n\
         # Written by muxtra check. Prints one fact per line: key<TAB>value.\n\
         fact() { printf '%s\\t%s\\n' \"$1\" \"$2\"; }\n\
         fact state \"$(timeout 120 systemctl is-system-running --wait 2>/dev/null)\"\n\
         fact failed \"$(systemctl --failed --no-legend --plain 2>/dev/null | awk '{print $1}' | paste -sd, -)\"\n\
         fact running \"$(systemctl list-units --type=service --state=running --no-legend --plain 2>/dev/null | wc -l)\"\n\
         fact hostname \"$(hostname)\"\n\
         fact memory \"$(free -m | awk '/^Mem:/{print $3}')\"\n\
         fact memtotal \"$(free -m | awk '/^Mem:/{print $2}')\"\n\
         fact disk \"$(df -m / | awk 'NR==2{print $3}')\"\n\
         fact parts \"$(lsblk -no PARTLABEL 2>/dev/null | grep '^muxtra-' | paste -sd, -)\"\n\
         fact uptime \"$(cut -d. -f1 /proc/uptime)\"\n\
         fact model \"$(cat /sys/class/dmi/id/product_name 2>/dev/null)\"\n\
         timeout 5 bash -c '</dev/tcp/deb.debian.org/443' 2>/dev/null && fact internet yes\n\
         ping -c 1 -W 2 127.0.0.1 >/dev/null 2>&1 && fact ping yes || fact ping no\n\
         [ -c /dev/tty1 ] && fact screen-off \"$(cat /sys/module/kernel/parameters/consoleblank 2>/dev/null)\"\n\
         lid=''; for p in HandleLidSwitch HandleLidSwitchExternalPower HandleLidSwitchDocked; do \
         v=$(timeout 5 busctl get-property org.freedesktop.login1 /org/freedesktop/login1 org.freedesktop.login1.Manager \"$p\" 2>/dev/null) || v='s \"?\"'; \
         v=${v#s \\\"}; lid=\"$lid${v%\\\"},\"; done; fact lid \"${lid%,}\"\n\
         sudo -n true 2>/dev/null && fact sudo nopass || fact sudo pass\n",
    );
    for service in &manifest.boot.start {
        let u = unit(service);
        s.push_str(&format!(
            "fact service:{u} \"$(systemctl is-active {} 2>/dev/null)\"\n",
            crate::quote(u)
        ));
    }
    if manifest.modules.network.contains(&Network::Wifi) {
        s.push_str(
            "fact service:iwd \"$(systemctl is-active iwd 2>/dev/null)\"\n\
             fact wifi-networks \"$(sudo -n sh -c 'ls /var/lib/iwd/*.psk 2>/dev/null | wc -l' 2>/dev/null)\"\n\
             wl=$(for d in /sys/class/net/*/wireless; do [ -d \"$d\" ] && basename \"$(dirname \"$d\")\"; done | head -1)\n\
             fact wifi-iface \"$wl\"\n\
             if [ -n \"$wl\" ]; then\n\
               fact wifi-ssid \"$(iwctl station \"$wl\" show 2>/dev/null | sed 's/\\x1b\\[[0-9;]*m//g' | sed -n 's/^ *Connected network  *//p')\"\n\
               sig=$(awk -v i=\"$wl:\" '$1==i{print int($4)}' /proc/net/wireless)\n\
               # Some drivers (like Broadcom's wl) leave that table empty. Ask iwd.\n\
               [ -n \"$sig\" ] && [ \"$sig\" != 0 ] || sig=$(iwctl station \"$wl\" show 2>/dev/null | sed 's/\\x1b\\[[0-9;]*m//g' | sed -n 's/^ *RSSI  *\\(-[0-9]*\\) dBm.*/\\1/p')\n\
               fact wifi-signal \"$sig\"\n\
               fact wifi-ps \"$(/usr/sbin/iw dev \"$wl\" get power_save 2>/dev/null | sed -n 's/^Power save: *//p')\"\n\
             fi\n",
        );
    }
    if manifest.hardware.bluetooth {
        s.push_str(
            "command -v bluetoothctl >/dev/null && fact bt-installed yes\n\
             fact bt-service \"$(systemctl is-active bluetooth 2>/dev/null)\"\n\
             fact bt-adapters \"$(ls /sys/class/bluetooth 2>/dev/null | grep -c '^hci')\"\n\
             timeout 5 bluetoothctl show 2>/dev/null | grep -q 'Powered: yes' && fact bt-powered yes\n",
        );
    }
    if manifest.modules.network.contains(&Network::Thunderbolt) {
        s.push_str(
            "fact tb-domains \"$(ls /sys/bus/thunderbolt/devices 2>/dev/null | grep -c '^domain')\"\n\
             fact tb-net \"$(ls /sys/class/net | grep -m1 '^thunderbolt')\"\n\
             PATH=\"$PATH:/usr/sbin:/sbin\" modinfo -n thunderbolt_net >/dev/null 2>&1 && fact tb-driver yes\n",
        );
    }
    // The default routes, as interface:metric (the kernel leaves out a
    // metric of 0), lowest first is the one used.
    s.push_str(
        r#"fact routes "$(ip -4 route show default 2>/dev/null | awk '{d = ""; m = 0; for (i = 1; i < NF; i++) { if ($i == "dev") d = $(i + 1); if ($i == "metric") m = $(i + 1) } if (d != "") print d ":" m}' | paste -sd, -)""#,
    );
    s.push('\n');
    s.push_str("command -v node >/dev/null && fact node \"$(node --version)\"\n");
    if manifest.modules.remote.contains(&Remote::Tailscale) {
        s.push_str(
            "command -v tailscale >/dev/null && fact tailscale \"$(tailscale version 2>/dev/null | head -1)\"\n\
             fact tailscale-state \"$(tailscale status --json 2>/dev/null | grep -o '\"BackendState\": *\"[A-Za-z]*\"' | grep -o '[A-Za-z]*\"$' | tr -d '\"')\"\n",
        );
    }
    if manifest.modules.remote.contains(&Remote::Mosh) {
        s.push_str("command -v mosh-server >/dev/null && fact mosh yes\n");
    }
    for agent in &manifest.modules.agents {
        let (id, cmd) = (agent.id(), agent.command());
        // Version, and 1 when signed in. The installers use ~/.local/bin.
        let signed_in = match agent {
            Agent::ClaudeCode => {
                "claude auth status --json 2>/dev/null | grep -q '\"loggedIn\": *true'"
            }
            Agent::Codex => "codex login status >/dev/null 2>&1",
        };
        s.push_str(&format!(
            "if PATH=\"$HOME/.local/bin:$PATH\" command -v {cmd} >/dev/null; then\n\
             \x20 fact agent:{id} \"$(PATH=\"$HOME/.local/bin:$PATH\" {cmd} --version 2>/dev/null | grep -o '[0-9][0-9.]*' | head -1)\"\n\
             \x20 (PATH=\"$HOME/.local/bin:$PATH\"; {signed_in}) && fact agent-in:{id} 1\n\
             fi\n"
        ));
    }
    for pkg in tool_packages(manifest) {
        s.push_str(&format!(
            "fact pkg:{pkg} \"$(dpkg-query -W -f='${{Status}}' {} 2>/dev/null)\"\n",
            crate::quote(&pkg)
        ));
    }
    // Locks: lock-list, lock-unlocked, lock-esp, lock-record, lock-changed,
    // lock-ssh.
    s.push_str("sudo -n /usr/sbin/muxtra-slot locks --facts 2>/dev/null\n");
    // The first start of a ready-made image: setup-state, setup-detail.
    s.push_str("[ -x /usr/lib/muxtra/setup ] && sudo -n /usr/lib/muxtra/setup status --facts 2>/dev/null\n");
    // A missing optional tool (like Node on the base starter) leaves the
    // last test false. That is a fact, not a failed probe.
    s.push_str("exit 0\n");
    s
}

/// Reads the probe's `key<TAB>value` lines.
pub fn parse_facts(output: &str) -> BTreeMap<String, String> {
    output
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

/// What the host saw before the probe ran.
#[derive(Debug, Clone, Default)]
pub struct Observed {
    /// Seconds from power on to the login prompt, if it got there.
    pub boot_seconds: Option<u64>,
    /// Whether SSH with your key worked.
    pub ssh: bool,
    /// Whether an SFTP session worked.
    pub sftp: bool,
    /// Checking a real Mac instead of the VM.
    pub real: bool,
}

/// "37 min", "2 h 5 min" or "3 days".
fn running_for(secs: u64) -> String {
    match secs {
        s if s < 3600 => format!("{} min", (s / 60).max(1)),
        s if s < 86400 => format!("{} h {} min", s / 3600, s % 3600 / 60),
        s if s < 2 * 86400 => "1 day".to_string(),
        s => format!("{} days", s / 86400),
    }
}

/// A Wi-Fi signal level in plain words.
fn signal_words(dbm: i64) -> &'static str {
    match dbm {
        d if d >= -60 => "strong",
        d if d >= -70 => "okay",
        _ => "weak",
    }
}

/// "a", "a and b", "a, b and c".
fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// A lock's id as people say it: "ssh" is "SSH settings".
fn lock_name(id: &str) -> String {
    if id == "ssh" {
        "SSH settings".to_string()
    } else {
        id.to_string()
    }
}

/// Whether the locked kernel, bootloader and SSH settings held (see `locks`).
fn locks_row(manifest: &Manifest, facts: &BTreeMap<String, String>) -> Check {
    let fact = |k: &str| facts.get(k).map(String::as_str).unwrap_or("");
    let list = |k: &str| -> Vec<String> {
        let mut v: Vec<String> = fact(k)
            .split(',')
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        v.sort();
        v
    };
    let mut wanted: Vec<String> = manifest
        .boot
        .locked
        .iter()
        .map(|l| l.id().to_string())
        .collect();
    wanted.sort();
    wanted.dedup();
    if wanted.is_empty() {
        return Check::new("Locks", Status::Pass, "nothing is locked in muxtra.toml");
    }
    let named = |ids: &[String]| and_list(&ids.iter().map(|i| lock_name(i)).collect::<Vec<_>>());
    let names = named(&wanted);
    if !facts.contains_key("lock-list") {
        return if fact("sudo") == "pass" {
            Check::new(
                "Locks",
                Status::Untested,
                "cannot read them: sudo asks for a password",
            )
        } else {
            Check::new(
                "Locks",
                Status::Fail,
                format!(
                    "muxtra.toml locks the {names}, but this system was built before locks existed. Run `muxtra update`"
                ),
            )
        };
    }
    let here = list("lock-list");
    if here != wanted {
        let now = if here.is_empty() {
            "nothing".to_string()
        } else {
            format!("the {}", named(&here))
        };
        return Check::new(
            "Locks",
            Status::Fail,
            format!(
                "muxtra.toml locks the {names}, but this system locks {now}. Run `muxtra update`"
            ),
        );
    }
    let unlocked = fact("lock-unlocked");
    let changed = fact("lock-changed-detail");
    // "kernel for 42 more min,ssh for 5 more min" -> kernel, ssh.
    let open: Vec<&str> = unlocked
        .split(',')
        .filter_map(|u| u.split_whitespace().next())
        .collect();
    let wants = |id: &str| wanted.iter().any(|w| w == id);
    // The boot partition is writable on purpose while the kernel or the
    // bootloader is unlocked; otherwise it must be read-only.
    let esp_must_be_ro = (wants("kernel") || wants("bootloader"))
        && !open.contains(&"kernel")
        && !open.contains(&"bootloader");
    let ssh_must_hold = wants("ssh") && !open.contains(&"ssh");
    if !changed.is_empty() {
        Check::new(
            "Locks",
            Status::Fail,
            format!(
                "changed outside Muxtra: {}. If that was not you, `muxtra update` puts a known build back",
                changed.replace(';', ", ")
            ),
        )
    } else if esp_must_be_ro && fact("lock-esp") != "ro" {
        Check::new(
            "Locks",
            Status::Fail,
            "the boot partition is writable, so the lock is not holding. `muxtra lock` or a restart locks it again",
        )
    } else if ssh_must_hold && fact("lock-ssh") != "held" {
        Check::new(
            "Locks",
            Status::Fail,
            "the SSH settings can be changed, so that lock is not holding. `muxtra lock` or a restart locks them again",
        )
    } else if fact("lock-own") == "open" {
        Check::new(
            "Locks",
            Status::Fail,
            "the list of locks can be changed, so the locks are not holding. A restart locks it again",
        )
    } else if !unlocked.is_empty() {
        Check::new(
            "Locks",
            Status::Pass,
            format!(
                "unlocked on purpose: {}. `muxtra lock` locks it again",
                unlocked.replace(',', ", ")
            ),
        )
    } else if fact("lock-record") != "yes" {
        Check::new(
            "Locks",
            Status::Fail,
            "no fingerprint of the boot files yet, so changes cannot be seen. Restart the Mac once",
        )
    } else {
        Check::new(
            "Locks",
            Status::Pass,
            format!("{names} locked, unchanged since Muxtra put them there"),
        )
    }
}

/// The first start of a ready-made image, if this is one.
fn setup_row(facts: &BTreeMap<String, String>) -> Option<Check> {
    let detail = facts.get("setup-detail").cloned().unwrap_or_default();
    let state = facts.get("setup-state").map(String::as_str)?;
    const NAME: &str = "First start";
    Some(match state {
        "done" => Check::new(
            NAME,
            Status::Pass,
            "set up from the settings the install wrote",
        ),
        "working" => Check::new(
            NAME,
            Status::Untested,
            format!("{detail} Run `muxtra check` again in a few minutes"),
        ),
        "failed" => Check::new(NAME, Status::Fail, detail),
        "waiting" => Check::new(NAME, Status::Fail, detail),
        _ => return None,
    })
}

/// Turns everything that was seen into the report rows.
pub fn report(
    manifest: &Manifest,
    plan: &Plan,
    seen: &Observed,
    facts: &BTreeMap<String, String>,
) -> Vec<Check> {
    let mut out = Vec::new();
    let fact = |k: &str| facts.get(k).map(String::as_str).unwrap_or("");
    let has = |r: Remote| manifest.modules.remote.contains(&r);

    if seen.real {
        // Reached over SSH, so it booted. Say how long ago.
        let up = fact("uptime").parse::<u64>().ok();
        out.push(Check::new(
            "Boots",
            Status::Pass,
            up.map_or("running".to_string(), |s| {
                format!("running for {}", running_for(s))
            }),
        ));
    } else {
        out.push(match seen.boot_seconds {
            Some(s) => Check::new("Boots", Status::Pass, format!("login in {s}s")),
            None => Check::new("Boots", Status::Fail, "never reached the login prompt"),
        });
    }

    if has(Remote::Ssh) {
        out.push(match (seen.ssh, seen.sftp) {
            (true, true) => Check::new(
                "SSH",
                Status::Pass,
                "you're in with your key (SFTP included)",
            ),
            (true, false) => Check::new("SSH", Status::Fail, "SSH works, but SFTP did not"),
            _ => Check::new("SSH", Status::Fail, "could not sign in with your key"),
        });
    }
    if !seen.ssh {
        // Nothing else can be checked without a way in.
        return out;
    }

    if seen.real {
        let model = fact("model");
        let wanted = &manifest.system.mac;
        out.push(if model == wanted {
            Check::new("Mac model", Status::Pass, model)
        } else {
            Check::new(
                "Mac model",
                Status::Fail,
                format!("this is a {model}, but muxtra.toml is for a {wanted}. Drivers are picked per model, so set system.mac and build again"),
            )
        });
    }

    let failed: Vec<&str> = fact("failed")
        .split(',')
        .filter(|s| !s.is_empty())
        .collect();
    // Services that must be running: everything in boot.start, plus the
    // Wi-Fi manager on Macs with Wi-Fi.
    let mut expected: Vec<String> = manifest
        .boot
        .start
        .iter()
        .map(|s| unit(s).to_string())
        .collect();
    if manifest.modules.network.contains(&Network::Wifi) {
        expected.push("iwd".to_string());
    }
    let not_running: Vec<String> = expected
        .into_iter()
        .filter(|u| fact(&format!("service:{u}")) != "active")
        .collect();
    out.push(
        if failed.is_empty() && not_running.is_empty() && fact("state") == "running" {
            Check::new(
                "Services",
                Status::Pass,
                format!("{} running, none failed", fact("running")),
            )
        } else if !failed.is_empty() {
            let noun = if failed.len() == 1 {
                "service"
            } else {
                "services"
            };
            Check::new(
                "Services",
                Status::Fail,
                format!("{} {noun} failed: {}", failed.len(), failed.join(", ")),
            )
        } else if !not_running.is_empty() {
            Check::new(
                "Services",
                Status::Fail,
                format!("not running: {}", not_running.join(", ")),
            )
        } else {
            Check::new(
                "Services",
                Status::Fail,
                format!("the system says it is \"{}\"", fact("state")),
            )
        },
    );

    out.push(if fact("internet") == "yes" {
        Check::new("Internet", Status::Pass, "reaches the Debian servers")
    } else {
        Check::new("Internet", Status::Fail, "cannot reach the internet")
    });

    out.push(if fact("ping") == "yes" {
        Check::new("Ping", Status::Pass, "works for your user")
    } else {
        Check::new(
            "Ping",
            Status::Fail,
            "your user is not allowed to ping. Systems built before this was fixed need `muxtra update`",
        )
    });

    if let Some(major) = plan.node_major {
        let version = fact("node");
        let wanted = format!("v{major}.");
        out.push(if version.starts_with(&wanted) {
            Check::new("Node", Status::Pass, version)
        } else if version.is_empty() {
            Check::new("Node", Status::Fail, "not installed")
        } else {
            Check::new(
                "Node",
                Status::Fail,
                format!("{version}, but muxtra.toml asks for Node {major}"),
            )
        });
    }

    if has(Remote::Tailscale) {
        let version = fact("tailscale");
        out.push(match (version.is_empty(), fact("tailscale-state")) {
            (true, _) => Check::new("Tailscale", Status::Fail, "not installed"),
            (false, "Running") => Check::new("Tailscale", Status::Pass, "installed and signed in"),
            (false, _) if seen.real => Check::new(
                "Tailscale",
                Status::Pass,
                "installed, not signed in yet. Run `muxtra tailscale login`",
            ),
            (false, _) => Check::new("Tailscale", Status::Pass, "installed, not signed in yet"),
        });
    }

    for agent in &manifest.modules.agents {
        let version = fact(&format!("agent:{}", agent.id()));
        let signed_in = fact(&format!("agent-in:{}", agent.id())) == "1";
        out.push(if version.is_empty() {
            Check::new(agent.name(), Status::Fail, "not installed")
        } else if signed_in {
            Check::new(agent.name(), Status::Pass, format!("{version}, signed in"))
        } else if seen.real {
            Check::new(
                agent.name(),
                Status::Pass,
                format!(
                    "{version}, not signed in yet. Run `muxtra {} login`",
                    agent.command()
                ),
            )
        } else {
            Check::new(
                agent.name(),
                Status::Pass,
                format!("{version}, not signed in yet"),
            )
        });
    }

    if has(Remote::Mosh) {
        out.push(if fact("mosh") == "yes" {
            Check::new("mosh", Status::Pass, "ready")
        } else {
            Check::new("mosh", Status::Fail, "not installed")
        });
    }

    let tools = tool_packages(manifest);
    if !tools.is_empty() {
        let missing: Vec<&String> = tools
            .iter()
            .filter(|p| !fact(&format!("pkg:{p}")).contains("installed"))
            .collect();
        out.push(if missing.is_empty() {
            Check::new(
                "Tools",
                Status::Pass,
                format!("{} installed", tools.join(", ")),
            )
        } else {
            Check::new(
                "Tools",
                Status::Fail,
                format!(
                    "missing: {}",
                    missing
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )
        });
    }

    let sudo_ok = if manifest.user.sudo_password {
        fact("sudo") == "pass"
    } else {
        fact("sudo") == "nopass"
    };
    out.push(match (sudo_ok, manifest.user.sudo_password) {
        (true, false) => Check::new("sudo", Status::Pass, "works without a password"),
        (true, true) => Check::new("sudo", Status::Pass, "asks for your password"),
        (false, false) => Check::new("sudo", Status::Fail, "asks for a password, but should not"),
        (false, true) => Check::new(
            "sudo",
            Status::Fail,
            "does not ask for a password, but should",
        ),
    });

    out.push(locks_row(manifest, facts));
    if let Some(row) = setup_row(facts) {
        out.push(row);
    }

    let memory = fact("memory");
    if !memory.is_empty() {
        let total = fact("memtotal")
            .parse::<f64>()
            .map(|mb| format!(" of {:.1} GB", mb / 1024.0))
            .unwrap_or_default();
        let when = if seen.real { "" } else { " at idle" };
        out.push(Check::new(
            "Memory",
            Status::Pass,
            format!("{memory} MB used{total}{when}"),
        ));
    }
    let parts: Vec<&str> = fact("parts").split(',').collect();
    let has_part = |p: &str| parts.contains(&p);
    let disk = fact("disk")
        .parse::<f64>()
        .map(|mb| format!("{:.1} GB used", mb / 1024.0))
        .unwrap_or_default();
    out.push(
        if !["muxtra-efi", "muxtra-root-a", "muxtra-home"]
            .iter()
            .all(|p| has_part(p))
        {
            Check::new(
                "Disk",
                Status::Fail,
                "the Muxtra partitions are not all there",
            )
        } else if has_part("muxtra-root-b") {
            Check::new("Disk", Status::Pass, format!("{disk}, slots A and B ready"))
        } else {
            Check::new(
                "Disk",
                Status::Pass,
                format!("{disk}, slot A only (this drive has no room for B)"),
            )
        },
    );
    out.push(screen_row(manifest, fact("screen-off")));
    out.push(lid_row(manifest, fact("lid")));

    let network = &manifest.modules.network;
    if network.contains(&Network::Wifi) {
        let saved: usize = fact("wifi-networks").parse().unwrap_or(0);
        let detail = match saved {
            0 => "no networks saved yet. Run `muxtra wifi add`, then build again".to_string(),
            1 => "1 network saved. It joins on a real Mac".to_string(),
            n => format!("{n} networks saved. They join on a real Mac"),
        };
        out.push(if !seen.real {
            Check::new("Wi-Fi", Status::RealMac, detail)
        } else if fact("wifi-iface").is_empty() {
            Check::new(
                "Wi-Fi",
                Status::Fail,
                "no Wi-Fi hardware found. The driver or firmware for this Mac's Wi-Fi is missing",
            )
        } else if !fact("wifi-ssid").is_empty() {
            let signal = fact("wifi-signal")
                .parse::<i64>()
                .map(|d| format!(", {} signal ({d} dBm)", signal_words(d)))
                .unwrap_or_default();
            Check::new(
                "Wi-Fi",
                Status::Pass,
                format!("connected to {}{signal}", fact("wifi-ssid")),
            )
        } else if saved == 0 {
            Check::new("Wi-Fi", Status::Untested, detail)
        } else {
            Check::new(
                "Wi-Fi",
                Status::Fail,
                "not connected to any saved network. Is one in range?",
            )
        });
        if seen.real && !fact("wifi-iface").is_empty() {
            out.push(wifi_power_row(manifest, fact("wifi-ps")));
        }
    }
    if let Some(row) = wired_first_row(fact("routes")) {
        out.push(row);
    }
    if manifest.hardware.bluetooth {
        out.push(if fact("bt-installed") != "yes" {
            Check::new(
                "Bluetooth",
                Status::Fail,
                "not installed. Build again, then `muxtra update`",
            )
        } else if !seen.real {
            Check::new(
                "Bluetooth",
                Status::RealMac,
                "installed. Can't be tested in a VM, needs a real Mac",
            )
        } else if fact("bt-adapters").parse::<u32>().unwrap_or(0) == 0 {
            Check::new("Bluetooth", Status::Fail, "no Bluetooth hardware found")
        } else if fact("bt-service") != "active" {
            Check::new(
                "Bluetooth",
                Status::Fail,
                "the Bluetooth service is not running",
            )
        } else if fact("bt-powered") == "yes" {
            Check::new("Bluetooth", Status::Pass, "on and ready to pair")
        } else {
            Check::new(
                "Bluetooth",
                Status::Fail,
                "found, but switched off. `bluetoothctl power on` switches it on",
            )
        });
    }
    if network.contains(&Network::Thunderbolt) {
        let tb_net = fact("tb-net");
        out.push(
            if let Some(why) = crate::hardware::no_thunderbolt(&manifest.system.mac) {
                Check::new(
                    "Thunderbolt",
                    Status::Unsupported,
                    format!("not supported on this Mac: {why}"),
                )
            } else if !seen.real {
                Check::new(
                    "Thunderbolt",
                    Status::RealMac,
                    "can't be tested in a VM, needs a real Mac",
                )
            } else if !tb_net.is_empty() {
                Check::new(
                    "Thunderbolt",
                    Status::Pass,
                    format!("cable connected ({tb_net})"),
                )
            } else if fact("tb-driver") != "yes" {
                Check::new(
                    "Thunderbolt",
                    Status::Fail,
                    "the Thunderbolt networking driver is missing",
                )
            } else if fact("tb-domains").parse::<u32>().unwrap_or(0) == 0 {
                Check::new(
                    "Thunderbolt",
                    Status::Fail,
                    "no Thunderbolt controller found",
                )
            } else {
                Check::new(
                    "Thunderbolt",
                    Status::Untested,
                    "ready. Plug in a Thunderbolt cable to another Mac to test it",
                )
            },
        );
    }
    out
}

/// Whether a cable wins over Wi-Fi, from the probe's `routes` fact
/// (`interface:metric,...`, IPv4 default routes). Only when both a wired
/// link (Ethernet or Thunderbolt) and Wi-Fi have one, so on a real Mac
/// with both connected; a virtual Mac has no Wi-Fi.
fn wired_first_row(routes: &str) -> Option<Check> {
    let mut wired: Option<(u32, &str)> = None;
    let mut wifi: Option<(u32, &str)> = None;
    for route in routes.split(',') {
        let Some((dev, metric)) = route.rsplit_once(':') else {
            continue;
        };
        let Ok(metric) = metric.parse::<u32>() else {
            continue;
        };
        let best = if dev.starts_with("wl") {
            &mut wifi
        } else if ["en", "eth", "thunderbolt"]
            .iter()
            .any(|p| dev.starts_with(p))
        {
            &mut wired
        } else {
            continue;
        };
        if best.is_none_or(|(m, _)| metric < m) {
            *best = Some((metric, dev));
        }
    }
    let ((wired_metric, wired_dev), (wifi_metric, wifi_dev)) = (wired?, wifi?);
    Some(if wired_metric < wifi_metric {
        Check::new(
            "Network",
            Status::Pass,
            format!(
                "wired first: traffic goes over the cable ({wired_dev}), Wi-Fi ({wifi_dev}) is the backup"
            ),
        )
    } else {
        Check::new(
            "Network",
            Status::Fail,
            format!(
                "traffic may go over Wi-Fi ({wifi_dev}) even with a cable connected ({wired_dev}). Systems built before this was fixed need `muxtra update`"
            ),
        )
    })
}

/// When the screen turns off, against `hardware.screen_off_minutes`.
/// `seconds` is what the running kernel says (its `consoleblank`): how long
/// the console waits with no typing before it turns the screen off, 0 for
/// never. Empty when the system has no screen console, which Muxtra then
/// leaves alone too.
fn screen_row(manifest: &Manifest, seconds: &str) -> Check {
    const NAME: &str = "Screen";
    let after = |secs: u64| {
        if secs.is_multiple_of(60) {
            format!("after {} min without typing", secs / 60)
        } else {
            format!("after {secs} s without typing")
        }
    };
    let want = u64::try_from(manifest.hardware.screen_off_minutes).unwrap_or(0) * 60;
    let Ok(got) = seconds.trim().parse::<u64>() else {
        return Check::new(
            NAME,
            Status::Untested,
            "this system does not say when its screen turns off",
        );
    };
    match (want, got) {
        (0, 0) => Check::new(
            NAME,
            Status::Pass,
            "stays on, as muxtra.toml asks (hardware.screen_off_minutes)",
        ),
        (w, g) if w == g => Check::new(NAME, Status::Pass, format!("turns off {}", after(g))),
        (0, g) => Check::new(
            NAME,
            Status::Fail,
            format!(
                "turns off {}, but muxtra.toml keeps it on (hardware.screen_off_minutes). `muxtra update` applies it",
                after(g)
            ),
        ),
        (w, 0) => Check::new(
            NAME,
            Status::Fail,
            format!(
                "stays on, but should turn off {}. `muxtra update` applies it",
                after(w)
            ),
        ),
        (w, g) => Check::new(
            NAME,
            Status::Fail,
            format!(
                "turns off {}, but should turn off {}. `muxtra update` applies it",
                after(g),
                after(w)
            ),
        ),
    }
}

/// What closing the lid does, against `hardware.sleep_on_lid_close`.
/// `live` is what logind says right now, as
/// `<HandleLidSwitch>,<HandleLidSwitchExternalPower>,<HandleLidSwitchDocked>`
/// with `?` for one it did not answer. An empty second one means "the same
/// as the first" (logind's own default).
fn lid_row(manifest: &Manifest, live: &str) -> Check {
    const NAME: &str = "Lid";
    const SETTING: &str = "hardware.sleep_on_lid_close";
    let parts: Vec<&str> = live.trim().split(',').map(str::trim).collect();
    let [battery, power, docked] = parts[..] else {
        return Check::new(
            NAME,
            Status::Untested,
            "this system does not say what closing the lid does",
        );
    };
    let power = if power.is_empty() { battery } else { power };
    if [battery, power, docked]
        .iter()
        .any(|a| *a == "?" || a.is_empty())
    {
        return Check::new(
            NAME,
            Status::Untested,
            "this system does not say what closing the lid does",
        );
    }
    let does = |action: &str| match action {
        "ignore" => "does nothing".to_string(),
        "suspend" | "hybrid-sleep" | "suspend-then-hibernate" | "sleep" => {
            "puts the Mac to sleep".to_string()
        }
        "hibernate" => "hibernates the Mac".to_string(),
        "poweroff" | "halt" => "turns the Mac off".to_string(),
        "reboot" | "kexec" | "soft-reboot" => "restarts the Mac".to_string(),
        "lock" => "locks the screen".to_string(),
        other => format!("does \"{other}\""),
    };
    if manifest.hardware.sleep_on_lid_close {
        // Sleep on battery and plugged in; with another screen plugged in,
        // nothing (logind's own default, and what Muxtra writes).
        let odd = [
            (battery, "suspend", ""),
            (power, "suspend", " while it is plugged in"),
            (docked, "ignore", " with another screen plugged in"),
        ]
        .into_iter()
        .find(|(a, want, _)| a != want);
        return match odd {
            None => Check::new(
                NAME,
                Status::Pass,
                format!("closing the lid puts the Mac to sleep, as muxtra.toml asks ({SETTING})"),
            ),
            Some((action, "suspend", when)) => Check::new(
                NAME,
                Status::Fail,
                format!(
                    "closing the lid {}{when}, but muxtra.toml asks for sleep ({SETTING}). `muxtra update` applies it",
                    does(action)
                ),
            ),
            Some((action, _, when)) => Check::new(
                NAME,
                Status::Fail,
                format!(
                    "closing the lid {}{when}, but muxtra.toml asks for sleep only without one ({SETTING}). `muxtra update` applies it",
                    does(action)
                ),
            ),
        };
    }
    let odd = [
        (battery, ""),
        (power, " while it is plugged in"),
        (docked, " with another screen plugged in"),
    ]
    .into_iter()
    .find(|(a, _)| *a != "ignore");
    match odd {
        None => Check::new(NAME, Status::Pass, "closing the lid does nothing"),
        Some((action, when)) => Check::new(
            NAME,
            Status::Fail,
            format!(
                "closing the lid {}{when}, but muxtra.toml says it should do nothing ({SETTING}). `muxtra update` applies it",
                does(action)
            ),
        ),
    }
}

/// Wi-Fi power saving on a real Mac, against `hardware.wifi_power_save`.
fn wifi_power_row(manifest: &Manifest, state: &str) -> Check {
    const NAME: &str = "Wi-Fi power saving";
    match (manifest.hardware.wifi_power_save, state) {
        (false, "off") => Check::new(
            NAME,
            Status::Pass,
            "off, so other machines reach this Mac even when it is idle",
        ),
        (false, "on") => Check::new(
            NAME,
            Status::Fail,
            "on, so other machines may not reach this Mac while it is idle. `muxtra update` turns it off",
        ),
        (true, "on") => Check::new(
            NAME,
            Status::Pass,
            "on, as muxtra.toml asks (hardware.wifi_power_save): saves power, but other machines may not reach this Mac while it is idle",
        ),
        (true, "off") => Check::new(
            NAME,
            Status::Fail,
            "off, but muxtra.toml turns it on (hardware.wifi_power_save). `muxtra update` turns it on",
        ),
        _ => Check::new(
            NAME,
            Status::Untested,
            "the Wi-Fi driver does not say whether it saves power",
        ),
    }
}

/// How many rows came out each way, for the summary line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tally {
    pub passed: usize,
    pub failed: usize,
    pub real_mac: usize,
    pub untested: usize,
    pub unsupported: usize,
}

pub fn tally(checks: &[Check]) -> Tally {
    let count = |s: Status| checks.iter().filter(|c| c.status == s).count();
    Tally {
        passed: count(Status::Pass),
        failed: count(Status::Fail),
        real_mac: count(Status::RealMac),
        untested: count(Status::Untested),
        unsupported: count(Status::Unsupported),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Inputs, plan};

    const AGENT: &str = include_str!("../../../starters/agent.toml");

    fn setup(text: &str) -> (Manifest, Plan) {
        let m = Manifest::parse(text).unwrap();
        let p = plan(
            &m,
            &Inputs {
                ssh_keys: vec!["ssh-ed25519 AAAA test".into()],
                password_hash: None,
                ..Default::default()
            },
        )
        .unwrap();
        (m, p)
    }

    fn healthy() -> BTreeMap<String, String> {
        parse_facts(
            "state\trunning\nfailed\t\nrunning\t21\nhostname\tagent-box\nmemory\t239\ndisk\t1100\n\
             parts\tmuxtra-efi,muxtra-root-a,muxtra-root-b,muxtra-home\nsudo\tnopass\nservice:ssh\tactive\nservice:tailscaled\tactive\nnode\tv26.13.1\n\
             tailscale\t1.104.7\ntailscale-state\tNeedsLogin\nmosh\tyes\npkg:git\tinstall ok installed\n\
             service:iwd\tactive\nwifi-networks\t1\ninternet\tyes\nping\tyes\nmemtotal\t1967\n\
             screen-off\t600\nlid\tignore,ignore,ignore\n\
             agent:claude-code\t2.1.331\nagent:codex\t0.172.0\nagent-in:codex\t1\n\
             lock-list\tbootloader,kernel,ssh\nlock-unlocked\t\nlock-esp\tro\nlock-record\tyes\n\
             lock-changed\t\nlock-changed-detail\t\nlock-ssh\theld\n",
        )
    }

    fn seen() -> Observed {
        Observed {
            boot_seconds: Some(24),
            ssh: true,
            sftp: true,
            real: false,
        }
    }

    #[test]
    fn probe_succeeds_without_optional_tools() {
        let m = Manifest::parse(include_str!("../../../starters/base.toml")).unwrap();
        let script = probe_script(&m);
        assert!(script.contains("command -v node"));
        assert!(script.ends_with("exit 0\n"));
    }

    #[test]
    fn healthy_agent_box() {
        let (m, p) = setup(AGENT);
        let checks = report(&m, &p, &seen(), &healthy());
        let names: Vec<&str> = checks.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Boots",
                "SSH",
                "Services",
                "Internet",
                "Ping",
                "Node",
                "Tailscale",
                "Claude Code",
                "Codex",
                "mosh",
                "Tools",
                "sudo",
                "Locks",
                "Memory",
                "Disk",
                "Screen",
                "Lid",
                "Wi-Fi",
                "Thunderbolt"
            ]
        );
        let t = tally(&checks);
        assert_eq!(
            (t.passed, t.failed, t.real_mac, t.unsupported),
            (17, 0, 1, 1)
        );
        let detail = |n: &str| checks.iter().find(|c| c.name == n).unwrap().detail.clone();
        assert_eq!(detail("Claude Code"), "2.1.331, not signed in yet");
        assert_eq!(detail("Codex"), "0.172.0, signed in");
        assert_eq!(detail("Screen"), "turns off after 10 min without typing");
        let script = probe_script(&m);
        // Asked only where there is a screen console to set, as on the Mac.
        assert!(script.contains(
            "[ -c /dev/tty1 ] && fact screen-off \"$(cat /sys/module/kernel/parameters/consoleblank 2>/dev/null)\"\n"
        ));
        assert!(script.contains("fact agent:claude-code"));
        assert!(script.contains("codex login status"));
        let tb = checks.iter().find(|c| c.name == "Thunderbolt").unwrap();
        assert_eq!(tb.status, Status::Unsupported);
        assert!(tb.detail.contains("no Linux driver"));
        let memory = checks.iter().find(|c| c.name == "Memory").unwrap();
        assert_eq!(memory.detail, "239 MB used of 1.9 GB at idle");
        let tailscale = checks.iter().find(|c| c.name == "Tailscale").unwrap();
        assert_eq!(tailscale.detail, "installed, not signed in yet");
        assert_eq!(checks[2].detail, "21 running, none failed");
    }

    #[test]
    fn failures_are_explained() {
        let (m, p) = setup(AGENT);
        let mut facts = healthy();
        facts.insert("state".into(), "degraded".into());
        facts.insert("failed".into(), "tailscaled.service".into());
        facts.insert("node".into(), "v20.19.2".into());
        facts.insert("pkg:git".into(), "".into());
        let checks = report(&m, &p, &seen(), &facts);
        let detail = |n: &str| checks.iter().find(|c| c.name == n).unwrap().clone();
        assert_eq!(detail("Services").status, Status::Fail);
        assert_eq!(
            detail("Services").detail,
            "1 service failed: tailscaled.service"
        );
        assert_eq!(
            detail("Node").detail,
            "v20.19.2, but muxtra.toml asks for Node 26"
        );
        assert_eq!(detail("Tools").detail, "missing: git");
        assert_eq!(tally(&checks).failed, 3);
    }

    #[test]
    fn locks_row_says_whether_they_held() {
        let (m, p) = setup(AGENT);
        let locks = |changes: &[(&str, &str)]| {
            let mut facts = healthy();
            for (k, v) in changes {
                facts.insert(k.to_string(), v.to_string());
            }
            report(&m, &p, &seen(), &facts)
                .into_iter()
                .find(|c| c.name == "Locks")
                .unwrap()
        };
        let ok = locks(&[]);
        assert_eq!(ok.status, Status::Pass);
        assert_eq!(
            ok.detail,
            "bootloader, kernel and SSH settings locked, unchanged since Muxtra put them there"
        );
        let ssh_open = locks(&[("lock-ssh", "open")]);
        assert_eq!(ssh_open.status, Status::Fail);
        assert!(ssh_open.detail.contains("SSH settings can be changed"));
        let ssh_unlocked = locks(&[
            ("lock-ssh", "open"),
            ("lock-unlocked", "ssh for 5 more min"),
        ]);
        assert_eq!(ssh_unlocked.status, Status::Pass);
        // Only SSH unlocked: the boot partition must still be read-only.
        let mixed = locks(&[
            ("lock-ssh", "open"),
            ("lock-esp", "rw"),
            ("lock-unlocked", "ssh for 5 more min"),
        ]);
        assert_eq!(mixed.status, Status::Fail);
        assert!(mixed.detail.contains("boot partition is writable"));
        // Only the kernel unlocked: the SSH settings must still hold.
        let mixed = locks(&[
            ("lock-ssh", "open"),
            ("lock-esp", "rw"),
            ("lock-unlocked", "kernel for 42 more min"),
        ]);
        assert_eq!(mixed.status, Status::Fail);
        assert!(mixed.detail.contains("SSH settings can be changed"));
        let changed = locks(&[
            ("lock-changed", "kernel"),
            ("lock-changed-detail", "slot A's initrd"),
        ]);
        assert_eq!(changed.status, Status::Fail);
        assert!(
            changed
                .detail
                .starts_with("changed outside Muxtra: slot A's initrd.")
        );
        let open = locks(&[("lock-esp", "rw")]);
        assert_eq!(open.status, Status::Fail);
        assert!(open.detail.contains("writable"));
        let unlocked = locks(&[
            ("lock-esp", "rw"),
            ("lock-unlocked", "kernel for 42 more min"),
        ]);
        assert_eq!(unlocked.status, Status::Pass);
        assert!(unlocked.detail.contains("kernel for 42 more min"));
        let other = locks(&[("lock-list", "kernel")]);
        assert_eq!(other.status, Status::Fail);
        assert!(other.detail.contains("this system locks the kernel"));
        let mut old = healthy();
        old.retain(|k, _| !k.starts_with("lock-"));
        let row = |f: &BTreeMap<String, String>| {
            report(&m, &p, &seen(), f)
                .into_iter()
                .find(|c| c.name == "Locks")
                .unwrap()
        };
        assert!(row(&old).detail.contains("before locks existed"));
        old.insert("sudo".into(), "pass".into());
        assert_eq!(row(&old).status, Status::Untested);
        let (none, p2) = setup(&AGENT.replace(
            "locked = [\"bootloader\", \"kernel\", \"ssh\"]",
            "locked = []",
        ));
        // Only SSH locked: the boot partition may be writable.
        let (only_ssh, p3) = setup(&AGENT.replace(
            "locked = [\"bootloader\", \"kernel\", \"ssh\"]",
            "locked = [\"ssh\"]",
        ));
        let mut facts = healthy();
        facts.insert("lock-list".into(), "ssh".into());
        facts.insert("lock-esp".into(), "rw".into());
        let r = report(&only_ssh, &p3, &seen(), &facts)
            .into_iter()
            .find(|c| c.name == "Locks")
            .unwrap();
        assert_eq!(r.status, Status::Pass, "{}", r.detail);
        assert_eq!(
            r.detail,
            "SSH settings locked, unchanged since Muxtra put them there"
        );
        let r = report(&none, &p2, &seen(), &healthy())
            .into_iter()
            .find(|c| c.name == "Locks")
            .unwrap();
        assert_eq!(r.detail, "nothing is locked in muxtra.toml");
        assert!(probe_script(&m).contains("muxtra-slot locks --facts"));
        assert_eq!(
            and_list(&["a".into(), "b".into(), "c".into()]),
            "a, b and c"
        );
        assert_eq!(and_list(&["a".into(), "b".into()]), "a and b");
    }

    fn real_mac() -> BTreeMap<String, String> {
        let mut f = healthy();
        for (k, v) in [
            ("uptime", "2220"),
            ("model", "MacBookPro13,3"),
            ("parts", "muxtra-efi,muxtra-root-a,muxtra-home"),
            ("wifi-iface", "wlan0"),
            ("wifi-ssid", "Example Net"),
            ("wifi-signal", "-75"),
            ("tb-domains", "2"),
            ("tb-net", ""),
            ("tb-driver", "yes"),
            ("wifi-ps", "off"),
        ] {
            f.insert(k.into(), v.into());
        }
        f
    }

    fn real_seen() -> Observed {
        Observed {
            boot_seconds: None,
            ssh: true,
            sftp: true,
            real: true,
        }
    }

    #[test]
    fn real_mac_report() {
        let (m, p) = setup(&AGENT.replace("iMac14,4", "MacBookPro13,3"));
        let checks = report(&m, &p, &real_seen(), &real_mac());
        let row = |n: &str| checks.iter().find(|c| c.name == n).unwrap().clone();
        assert_eq!(row("Boots").detail, "running for 37 min");
        assert_eq!(row("Mac model").status, Status::Pass);
        assert_eq!(
            row("Wi-Fi").detail,
            "connected to Example Net, weak signal (-75 dBm)"
        );
        assert_eq!(row("Thunderbolt").status, Status::Untested);
        assert_eq!(
            row("Disk").detail,
            "1.1 GB used, slot A only (this drive has no room for B)"
        );
        assert!(row("Tailscale").detail.contains("muxtra tailscale login"));
        let t = tally(&checks);
        assert_eq!((t.passed, t.failed, t.untested), (20, 0, 1));
        assert_eq!(row("Ping").status, Status::Pass);
        assert_eq!(row("Screen").status, Status::Pass);
        assert_eq!(row("Lid").detail, "closing the lid does nothing");
        assert_eq!(row("Wi-Fi power saving").status, Status::Pass);
        // Not asked for, so no Bluetooth row.
        assert!(!checks.iter().any(|c| c.name == "Bluetooth"));
        assert!(row("Claude Code").detail.contains("muxtra claude login"));
    }

    #[test]
    fn real_mac_problems() {
        let (m, p) = setup(&AGENT.replace("iMac14,4", "MacBookPro14,3"));
        let mut facts = real_mac();
        facts.insert("wifi-ssid".into(), "".into());
        facts.insert("tb-domains".into(), "0".into());
        facts.remove("internet");
        let checks = report(&m, &p, &real_seen(), &facts);
        let row = |n: &str| checks.iter().find(|c| c.name == n).unwrap().clone();
        assert!(row("Mac model").detail.contains("muxtra.toml is for a"));
        assert!(row("Wi-Fi").detail.starts_with("not connected"));
        assert_eq!(row("Thunderbolt").detail, "no Thunderbolt controller found");
        assert_eq!(row("Internet").status, Status::Fail);
        assert_eq!(tally(&checks).failed, 4);
        assert_eq!(running_for(7500), "2 h 5 min");
    }

    #[test]
    fn wifi_power_saving_and_ping() {
        let (m, p) = setup(&AGENT.replace("iMac14,4", "MacBookPro13,3"));
        let mut facts = real_mac();
        facts.insert("wifi-ps".into(), "on".into());
        facts.insert("ping".into(), "no".into());
        let checks = report(&m, &p, &real_seen(), &facts);
        let row = |n: &str| checks.iter().find(|c| c.name == n).unwrap().clone();
        assert_eq!(row("Wi-Fi power saving").status, Status::Fail);
        assert!(row("Wi-Fi power saving").detail.contains("muxtra update"));
        assert_eq!(row("Ping").status, Status::Fail);
        // Turned on in muxtra.toml: on passes, off does not.
        let (on, p_on) = setup(&format!(
            "{}\n[hardware]\nwifi_power_save = true\n",
            AGENT.replace("iMac14,4", "MacBookPro13,3")
        ));
        let ps = |facts: &BTreeMap<String, String>| {
            report(&on, &p_on, &real_seen(), facts)
                .into_iter()
                .find(|c| c.name == "Wi-Fi power saving")
                .unwrap()
        };
        assert_eq!(ps(&facts).status, Status::Pass);
        facts.insert("wifi-ps".into(), "off".into());
        assert_eq!(ps(&facts).status, Status::Fail);
        // Only real Macs have Wi-Fi to ask.
        let vm = report(&m, &p, &seen(), &healthy());
        assert!(!vm.iter().any(|c| c.name == "Wi-Fi power saving"));
        let script = probe_script(&m);
        assert!(script.contains("get power_save"));
        assert!(script.contains("fact ping yes"));
    }

    #[test]
    fn screen_row_compares_the_kernel_with_muxtra_toml() {
        let row = |text: &str, seconds: Option<&str>, real: bool| {
            let (m, p) = setup(text);
            let mut facts = if real { real_mac() } else { healthy() };
            match seconds {
                Some(s) => facts.insert("screen-off".into(), s.into()),
                None => facts.remove("screen-off"),
            };
            let seen = if real { real_seen() } else { seen() };
            report(&m, &p, &seen, &facts)
                .into_iter()
                .find(|c| c.name == "Screen")
                .expect("every report has a Screen row")
        };
        let set = |minutes: i64| format!("{AGENT}\n[hardware]\nscreen_off_minutes = {minutes}\n");
        for real in [false, true] {
            let usual = row(AGENT, Some("600"), real);
            assert_eq!(usual.status, Status::Pass);
            assert_eq!(usual.detail, "turns off after 10 min without typing");
            let never = row(&set(0), Some("0"), real);
            assert_eq!(never.status, Status::Pass);
            assert_eq!(
                never.detail,
                "stays on, as muxtra.toml asks (hardware.screen_off_minutes)"
            );
            assert_eq!(
                row(&set(1), Some("60"), real).detail,
                "turns off after 1 min without typing"
            );
            // A system from before this setting: its screen never turns off.
            let old = row(AGENT, Some("0"), real);
            assert_eq!(old.status, Status::Fail);
            assert_eq!(
                old.detail,
                "stays on, but should turn off after 10 min without typing. `muxtra update` applies it"
            );
            let changed = row(&set(0), Some("600"), real);
            assert_eq!(changed.status, Status::Fail);
            assert_eq!(
                changed.detail,
                "turns off after 10 min without typing, but muxtra.toml keeps it on (hardware.screen_off_minutes). `muxtra update` applies it"
            );
            let other = row(&set(30), Some("90"), real);
            assert_eq!(other.status, Status::Fail);
            assert_eq!(
                other.detail,
                "turns off after 90 s without typing, but should turn off after 30 min without typing. `muxtra update` applies it"
            );
            // A kernel with no console to ask is not a failure.
            for silent in [None, Some("")] {
                assert_eq!(row(AGENT, silent, real).status, Status::Untested);
            }
        }
    }

    #[test]
    fn lid_row_compares_logind_with_muxtra_toml() {
        let row = |text: &str, live: Option<&str>, real: bool| {
            let (m, p) = setup(text);
            let mut facts = if real { real_mac() } else { healthy() };
            match live {
                Some(s) => facts.insert("lid".into(), s.into()),
                None => facts.remove("lid"),
            };
            let seen = if real { real_seen() } else { seen() };
            report(&m, &p, &seen, &facts)
                .into_iter()
                .find(|c| c.name == "Lid")
                .expect("every report has a Lid row")
        };
        let sleepy = format!("{AGENT}\n[hardware]\nsleep_on_lid_close = true\n");
        for real in [false, true] {
            let usual = row(AGENT, Some("ignore,ignore,ignore"), real);
            assert_eq!(usual.status, Status::Pass);
            assert_eq!(usual.detail, "closing the lid does nothing");
            let asked = row(&sleepy, Some("suspend,suspend,ignore"), real);
            assert_eq!(asked.status, Status::Pass);
            assert_eq!(
                asked.detail,
                "closing the lid puts the Mac to sleep, as muxtra.toml asks (hardware.sleep_on_lid_close)"
            );
            // A system from before this setting: logind's own default, where
            // an empty second value means the same as the first.
            for old in ["suspend,,ignore", "suspend,suspend,ignore"] {
                let old = row(AGENT, Some(old), real);
                assert_eq!(old.status, Status::Fail);
                assert_eq!(
                    old.detail,
                    "closing the lid puts the Mac to sleep, but muxtra.toml says it should do nothing (hardware.sleep_on_lid_close). `muxtra update` applies it"
                );
            }
            assert_eq!(
                row(&sleepy, Some("suspend,,ignore"), real).status,
                Status::Pass
            );
            let plugged = row(AGENT, Some("ignore,suspend,ignore"), real);
            assert_eq!(plugged.status, Status::Fail);
            assert!(
                plugged.detail.starts_with(
                    "closing the lid puts the Mac to sleep while it is plugged in, but"
                )
            );
            let docked = row(AGENT, Some("ignore,ignore,poweroff"), real);
            assert_eq!(docked.status, Status::Fail);
            assert!(docked.detail.starts_with(
                "closing the lid turns the Mac off with another screen plugged in, but"
            ));
            let changed = row(&sleepy, Some("ignore,ignore,ignore"), real);
            assert_eq!(changed.status, Status::Fail);
            assert_eq!(
                changed.detail,
                "closing the lid does nothing, but muxtra.toml asks for sleep (hardware.sleep_on_lid_close). `muxtra update` applies it"
            );
            let half = row(&sleepy, Some("suspend,ignore,ignore"), real);
            assert_eq!(half.status, Status::Fail);
            assert!(half.detail.contains("does nothing while it is plugged in"));
            // With another screen plugged in, sleep is not asked for either.
            let docked_off = row(&sleepy, Some("suspend,suspend,poweroff"), real);
            assert_eq!(docked_off.status, Status::Fail);
            assert_eq!(
                docked_off.detail,
                "closing the lid turns the Mac off with another screen plugged in, but muxtra.toml asks for sleep only without one (hardware.sleep_on_lid_close). `muxtra update` applies it"
            );
            assert_eq!(
                row(&sleepy, Some("suspend,suspend,suspend"), real).status,
                Status::Fail
            );
            // A logind that does not answer is not a failure.
            for silent in [
                None,
                Some(""),
                Some("?,?,?"),
                Some("ignore,ignore"),
                Some("ignore,?,ignore"),
            ] {
                assert_eq!(
                    row(AGENT, silent, real).status,
                    Status::Untested,
                    "{silent:?}"
                );
            }
        }
        let script = probe_script(&Manifest::parse(AGENT).unwrap());
        for p in [
            "HandleLidSwitch ",
            "HandleLidSwitchExternalPower ",
            "HandleLidSwitchDocked;",
        ] {
            assert!(script.contains(p), "{p}");
        }
    }

    #[test]
    fn lid_probe_reads_logind_answers() {
        // The probe line turns busctl's `s "ignore"` into `ignore`, and a
        // property it cannot read into `?`. Run it with a stand-in busctl.
        let script = probe_script(&Manifest::parse(AGENT).unwrap());
        let line = script
            .lines()
            .skip_while(|l| !l.starts_with("lid=''"))
            .take_while(|l| !l.starts_with("sudo -n true"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(line.contains("fact lid"), "{line}");
        for (answers, want) in [
            ("ignore ignore ignore", "ignore,ignore,ignore"),
            ("suspend - ignore", "suspend,,ignore"),
            ("suspend x ignore", "suspend,?,ignore"),
        ] {
            let fake = format!(
                "fact() {{ printf '%s\\t%s\\n' \"$1\" \"$2\"; }}\n\
                 timeout() {{ shift; \"$@\"; }}\n\
                 set -- {answers}; a=$1 b=$2 c=$3\n\
                 busctl() {{ case \"$5\" in HandleLidSwitch) v=$a;; HandleLidSwitchExternalPower) v=$b;; *) v=$c;; esac; \
                 case $v in x) return 1;; -) echo 's \"\"';; *) echo \"s \\\"$v\\\"\";; esac; }}\n{line}\n"
            );
            let out = std::process::Command::new("bash")
                .arg("-c")
                .arg(&fake)
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                format!("lid\t{want}\n"),
                "{answers}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    #[test]
    fn routes_probe_reads_ip_route() {
        // Run the probe line with a stand-in `ip` that prints what Linux
        // does for a Mac with a cable and Wi-Fi (no metric means 0).
        let script = probe_script(&Manifest::parse(AGENT).unwrap());
        let line = script
            .lines()
            .find(|l| l.starts_with("fact routes "))
            .expect("the probe reads the default routes");
        let fake = format!(
            "fact() {{ printf '%s\\t%s\\n' \"$1\" \"$2\"; }}\n\
             ip() {{ printf '%s\\n' \
             'default via 192.168.1.1 dev enp0s20u1 proto dhcp src 192.168.1.9 metric 100' \
             'default via 192.168.1.1 dev wlan0 proto dhcp src 192.168.1.8 metric 600' \
             'default via 10.0.0.1 dev eth1'; }}\n{line}\n"
        );
        let out = std::process::Command::new("bash")
            .arg("-c")
            .arg(&fake)
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "routes\tenp0s20u1:100,wlan0:600,eth1:0\n",
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn network_row_only_when_a_cable_and_wifi_are_both_up() {
        let row = |routes: &str| wired_first_row(routes);
        // A virtual Mac, or a Mac on only one of them: no row.
        assert!(row("").is_none());
        assert!(row("enp0s2:100").is_none());
        assert!(row("wlan0:600").is_none());
        assert!(row("tailscale0:0,wlan0:600").is_none());
        let pass = row("enp0s20u1:100,wlan0:600").unwrap();
        assert_eq!((pass.name.as_str(), pass.status), ("Network", Status::Pass));
        assert!(pass.detail.contains("enp0s20u1"), "{}", pass.detail);
        let tb = row("wlan0:600,thunderbolt0:200").unwrap();
        assert_eq!(tb.status, Status::Pass);
        // Before the fix: both 1024, and the kernel may pick Wi-Fi.
        let same = row("enp0s20u1:1024,wlan0:1024").unwrap();
        assert_eq!(same.status, Status::Fail);
        assert!(same.detail.contains("muxtra update"), "{}", same.detail);
        assert_eq!(row("eth0:700,wlan0:600").unwrap().status, Status::Fail);
        // The lowest metric of each kind counts.
        assert_eq!(
            row("eth0:1024,wlan0:600,enp1s0:100").unwrap().status,
            Status::Pass
        );
    }

    #[test]
    fn bluetooth_row_when_asked_for() {
        let text = format!(
            "{}\n[hardware]\nbluetooth = true\n",
            AGENT.replace("iMac14,4", "MacBookPro13,3")
        );
        let (m, p) = setup(&text);
        assert!(probe_script(&m).contains("bluetoothctl show"));
        let mut facts = real_mac();
        let bt = |facts: &BTreeMap<String, String>, seen: &Observed| {
            report(&m, &p, seen, facts)
                .into_iter()
                .find(|c| c.name == "Bluetooth")
                .unwrap()
        };
        assert_eq!(bt(&facts, &real_seen()).status, Status::Fail);
        facts.insert("bt-installed".into(), "yes".into());
        assert_eq!(bt(&facts, &seen()).status, Status::RealMac);
        assert_eq!(
            bt(&facts, &real_seen()).detail,
            "no Bluetooth hardware found"
        );
        facts.insert("bt-adapters".into(), "1".into());
        facts.insert("bt-service".into(), "active".into());
        assert_eq!(bt(&facts, &real_seen()).status, Status::Fail);
        facts.insert("bt-powered".into(), "yes".into());
        assert_eq!(bt(&facts, &real_seen()).status, Status::Pass);
    }

    #[test]
    fn a_drive_without_room_for_slot_b_still_passes() {
        let (m, p) = setup(AGENT);
        let mut facts = healthy();
        facts.insert(
            "parts".into(),
            "muxtra-efi,muxtra-root-a,muxtra-home".into(),
        );
        let disk = |facts: &BTreeMap<String, String>| {
            report(&m, &p, &seen(), facts)
                .into_iter()
                .find(|c| c.name == "Disk")
                .unwrap()
        };
        assert_eq!(disk(&facts).status, Status::Pass);
        assert!(
            disk(&facts)
                .detail
                .ends_with("slot A only (this drive has no room for B)")
        );
        facts.insert("parts".into(), "muxtra-efi,muxtra-home".into());
        assert_eq!(disk(&facts).status, Status::Fail);
    }

    #[test]
    fn no_ssh_stops_early() {
        let (m, p) = setup(AGENT);
        let checks = report(
            &m,
            &p,
            &Observed {
                boot_seconds: Some(30),
                ssh: false,
                sftp: false,
                real: false,
            },
            &BTreeMap::new(),
        );
        assert_eq!(checks.len(), 2);
        assert_eq!(checks[1].status, Status::Fail);
    }

    #[test]
    fn probe_asks_about_what_the_manifest_wants() {
        let (m, _) = setup(AGENT);
        let script = probe_script(&m);
        assert!(script.contains("fact service:ssh \"$(systemctl is-active 'ssh'"));
        assert!(script.contains("fact service:tailscaled"));
        assert!(script.contains("pkg:git"));
        assert!(!script.contains("pkg:node"));
        assert!(script.contains("mosh-server"));
        assert!(
            script.contains("RSSI"),
            "falls back to iwd for the Wi-Fi signal"
        );
    }

    #[test]
    fn facts_parse_with_empty_values() {
        let f = parse_facts("failed\t\nstate\trunning\nnoise without a tab\n");
        assert_eq!(f.get("failed").map(String::as_str), Some(""));
        assert_eq!(f.get("state").map(String::as_str), Some("running"));
        assert_eq!(f.len(), 2);
    }
}

#[cfg(test)]
mod wifi_tests {
    use super::*;
    use crate::{Inputs, plan};

    #[test]
    fn iwd_not_running_fails_services() {
        let m = Manifest::parse(include_str!("../../../starters/agent.toml")).unwrap();
        let p = plan(
            &m,
            &Inputs {
                ssh_keys: vec!["ssh-ed25519 AAAA t".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let facts = parse_facts(
            "state\trunning\nfailed\t\nrunning\t20\nservice:ssh\tactive\nservice:tailscaled\tactive\n\
             service:iwd\tinactive\nwifi-networks\t0\nparts\tmuxtra-efi,muxtra-root-a,muxtra-root-b,muxtra-home\nsudo\tnopass\n",
        );
        let seen = Observed {
            boot_seconds: Some(20),
            ssh: true,
            sftp: true,
            real: false,
        };
        let checks = report(&m, &p, &seen, &facts);
        let row = |n: &str| checks.iter().find(|c| c.name == n).unwrap().clone();
        assert_eq!(row("Services").detail, "not running: iwd");
        assert!(row("Wi-Fi").detail.contains("muxtra wifi add"));
        assert!(probe_script(&m).contains("service:iwd"));
    }
}
