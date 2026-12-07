// SPDX-License-Identifier: LGPL-3.0-or-later
//! Process side: run `./run ansible...` / `./run ansible-playbook...` with
//! argv vectors (never a shell), read sops secrets one value at a time,
//! find the repo root, and the fake `Runner` used by the roll tests.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::time_util::{now_secs, utc_rfc3339};

/// Inventory flags shared by every ansible call, like the shell's $INV.
pub const INVENTORY_ARGS: &[&str] = &[
    "-i",
    "inventory/boxes.sops_accounts.yml",
    "-i",
    "inventory/sw1_groups.yml",
];

/// Anything that can run the ansible wrapper and the playbook. The roll
/// state machine only sees this trait, so tests inject scripted fakes.
pub trait Runner {
    /// Run `./run ansible <inv> <host> -m shell -a <arg>` in the ansible
    /// dir; combined stdout+stderr like the shell's `2>&1`.
    fn ansible_shell(&mut self, host: &str, cmd: &str) -> String;
    /// Run the volume playbook for one box; combined output. `check` adds
    /// `--check`. The exit status is ignored, like the shell's `|| true`.
    fn playbook(&mut self, target: &str, check: bool) -> String;
    /// Credential files that a group or the world could read, one `BAD ...` line each; empty = fine. The shop re-chmods
    /// account homes from time to time, so the role declares only the secret files and this guards them at every roll.
    fn secret_modes(&mut self, host: &str) -> String;
}

/// Run on the box: the home must have other=0, and no file that holds a credential (`~/.seaweedfs/*`, `~/cold/etc/*`, the TLS key)
/// may have any group or other bit.
pub const SECRET_MODES_CMD: &str = "[ $(( $(stat -c %a ~) % 10 )) -eq 0 ] || echo \"BAD home $(stat -c %a ~) (other bits set)\"; \
find ~/.seaweedfs ~/cold/etc ~/cold/tls/key.pem -type f -perm /077 -printf 'BAD %m %p\\n' 2>/dev/null; true";

/// The real runner: `./run` in `<root>/ansible` with the two auth env vars.
pub struct RealRunner {
    pub ansible_dir: PathBuf,
    pub playbook: String,
}

impl RealRunner {
    /// `$(id -u)` must expand on the BOX, so it travels literally inside
    /// the single `-a` argument (no local shell involved at all).
    fn shell_arg(cmd: &str) -> String {
        format!("export XDG_RUNTIME_DIR=/run/user/$(id -u); {cmd}")
    }

    fn run_run(&self, args: &[&str]) -> String {
        let out = Command::new("./run")
            .args(args)
            .current_dir(&self.ansible_dir)
            .env("CPMD_AUTH", "key")
            .env("CRFS_AUTH", "key")
            .output();
        match out {
            Ok(o) => {
                let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
                s.push_str(&String::from_utf8_lossy(&o.stderr));
                s
            }
            Err(e) => format!("failed to run ./run: {e}"),
        }
    }
}

impl Runner for RealRunner {
    fn ansible_shell(&mut self, host: &str, cmd: &str) -> String {
        let arg = Self::shell_arg(cmd);
        let mut args: Vec<&str> = vec!["ansible"];
        args.extend_from_slice(INVENTORY_ARGS);
        args.extend_from_slice(&[host, "-m", "shell", "-a", &arg]);
        self.run_run(&args)
    }

    fn playbook(&mut self, target: &str, check: bool) -> String {
        let mut owned: Vec<String> = vec!["ansible-playbook".to_owned()];
        for a in INVENTORY_ARGS {
            owned.push((*a).to_owned());
        }
        owned.push(self.playbook.clone());
        owned.push("-e".to_owned());
        owned.push(format!("target={target}"));
        owned.push("-e".to_owned());
        owned.push("seaweedfs_volume_start=true".to_owned());
        if check {
            owned.push("--check".to_owned());
        }
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        self.run_run(&refs)
    }

    fn secret_modes(&mut self, host: &str) -> String {
        self.ansible_shell(host, SECRET_MODES_CMD)
            .lines()
            .filter(|l| l.trim_start().starts_with("BAD "))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// `<root>` = the nearest parent of the current dir holding
/// `catalog/cld.toml`.
pub fn find_root(start: &Path) -> Option<PathBuf> {
    let mut dir = if start.is_file() {
        start.parent()?.to_path_buf()
    } else {
        start.to_path_buf()
    };
    loop {
        if dir.join("catalog/cld.toml").is_file() {
            return Some(dir);
        }
        if !dir.pop() {
            return None;
        }
    }
}

/// Current time like the shell's `date -Iseconds` for the `== box <time>`
/// line: ask `date` first (argv, no shell), UTC fallback otherwise.
pub fn now_rfc3339() -> String {
    if let Ok(out) = Command::new("date").arg("-Iseconds").output()
        && out.status.success()
    {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !s.is_empty() {
            return s;
        }
    }
    utc_rfc3339(now_secs() as u64)
}

/// One entry of `ansible/requirements.yml`: the repository and the git version it is installed at.
#[derive(Debug, PartialEq, Eq)]
pub struct CollectionPin {
    pub url: String,
    pub version: String,
}

/// The `- name:` / `version:` pairs of `requirements.yml` (line based: the file is flat and ours). An entry without a `version:` line has an empty version.
pub fn parse_requirements(text: &str) -> Vec<CollectionPin> {
    let mut pins: Vec<CollectionPin> = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('#') {
            continue;
        }
        if let Some(url) = l.strip_prefix("- name: ") {
            pins.push(CollectionPin {
                url: url.trim().to_owned(),
                version: String::new(),
            });
        } else if let Some(v) = l.strip_prefix("version: ")
            && let Some(last) = pins.last_mut()
        {
            last.version = v.trim().trim_matches(['"', '\'']).to_owned();
        }
    }
    pins
}

/// A full git commit id (40 lower-case hex digits): the only form of version that is a pin.
pub fn is_commit(version: &str) -> bool {
    version.len() == 40
        && version
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Reinstall the collections of `requirements.yml` into this checkout's own untracked `collections/` on EVERY run, and print the
/// commit each one is taken from. Since 2026-11-04 the file pins every collection by commit (a bump of a pin is a commit of this repository,
/// and a commit under ansible/ starts the roll deploy, the operator runbook): the pinned id is printed as it is. An entry that still
/// names a branch is installed as before and printed with the head of that branch (`git ls-remote`, asked right before the install)
/// and the words NOT PINNED, so a run that used moving code says so.
pub fn refresh_collections(ansible_dir: &Path, out: &mut dyn FnMut(&str)) -> Result<(), String> {
    let req = std::fs::read_to_string(ansible_dir.join("requirements.yml"))
        .map_err(|e| format!("cannot read requirements.yml: {e}"))?;
    for pin in parse_requirements(&req) {
        let name = pin
            .url
            .rsplit('/')
            .next()
            .unwrap_or(&pin.url)
            .trim_end_matches(".git");
        if is_commit(&pin.version) {
            out(&format!("collection {name} @ {} (pinned)", pin.version));
            continue;
        }
        let branch = if pin.version.is_empty() {
            "main"
        } else {
            pin.version.as_str()
        };
        let o = Command::new("git")
            .args(["ls-remote", &pin.url, &format!("refs/heads/{branch}")])
            .output()
            .map_err(|e| format!("git ls-remote {}: {e}", pin.url))?;
        let text = String::from_utf8_lossy(&o.stdout);
        let sha = text.split_whitespace().next().unwrap_or("unknown");
        out(&format!(
            "collection {name} @ {sha} (follows {branch}, NOT PINNED)"
        ));
    }
    let st = Command::new("./run")
        .args([
            "ansible-galaxy",
            "collection",
            "install",
            "-r",
            "requirements.yml",
            "-p",
            "collections",
            "--force",
        ])
        .current_dir(ansible_dir)
        .stdout(std::process::Stdio::null())
        .status()
        .map_err(|e| format!("ansible-galaxy: {e}"))?;
    if st.success() {
        Ok(())
    } else {
        Err("ansible-galaxy collection install failed".to_owned())
    }
}

/// The playbook of the volume role when `$SWFS_PLAYBOOK` is not set: the one the PINNED collection ships, by its collection name (ansible-playbook resolves it in
/// `ansible/collections`, installed at the commit of requirements.yml). So the playbook and the role it calls are always the same commit, on any machine: the old
/// default was a path in a cswd working copy under $HOME, which does not exist on the deploy host, where the roll runs as a deploy (the operator runbook).
pub const DEFAULT_PLAYBOOK: &str = "corbet.cswd.seaweedfs_volume";

/// Default playbook: `$SWFS_PLAYBOOK` or [`DEFAULT_PLAYBOOK`].
pub fn default_playbook() -> String {
    playbook_or_default(std::env::var("SWFS_PLAYBOOK").ok())
}

fn playbook_or_default(env: Option<String>) -> String {
    match env {
        Some(p) if !p.is_empty() => p,
        _ => DEFAULT_PLAYBOOK.to_owned(),
    }
}

#[cfg(test)]
pub mod fake {
    use super::*;

    /// Scripted `Runner`: queued outputs for shell/playbook calls plus a
    /// full record of what was asked, so tests assert order and flags.
    #[derive(Debug, Default)]
    pub struct FakeRunner {
        pub shell_outputs: std::collections::VecDeque<String>,
        pub playbook_outputs: std::collections::VecDeque<String>,
        pub shell_calls: Vec<(String, String)>,
        pub playbook_calls: Vec<(String, bool)>,
        pub secret_outputs: std::collections::VecDeque<String>,
        pub secret_calls: Vec<String>,
    }

    impl Runner for FakeRunner {
        fn ansible_shell(&mut self, host: &str, cmd: &str) -> String {
            self.shell_calls.push((host.to_owned(), cmd.to_owned()));
            self.shell_outputs.pop_front().unwrap_or_default()
        }

        fn playbook(&mut self, target: &str, check: bool) -> String {
            self.playbook_calls.push((target.to_owned(), check));
            self.playbook_outputs.pop_front().unwrap_or_default()
        }

        fn secret_modes(&mut self, host: &str) -> String {
            self.secret_calls.push(host.to_owned());
            self.secret_outputs.pop_front().unwrap_or_default()
        }
    }

    #[test]
    fn secret_modes_command_checks_home_and_secret_paths() {
        assert!(SECRET_MODES_CMD.contains("stat -c %a ~"));
        assert!(SECRET_MODES_CMD.contains("~/.seaweedfs") && SECRET_MODES_CMD.contains("~/cold/tls/key.pem"));
        assert!(SECRET_MODES_CMD.contains("-perm /077"));
    }

    #[test]
    fn shell_arg_keeps_dollar_for_the_box() {
        let a = RealRunner::shell_arg("echo hi");
        assert_eq!(a, "export XDG_RUNTIME_DIR=/run/user/$(id -u); echo hi");
        assert!(a.contains("$(id -u)"));
    }
}

#[cfg(test)]
mod pin_tests {
    use super::*;

    const SAMPLE: &str = "---\n# comment\ncollections:\n  - name: https://git.example.org/org/cpmd.git\n    type: git\n    version: 5dc1f60d455dad9d396db47f7a8b4885445792e4\n  - name: https://git.corbet.ch/corbet-infra/crfs.git\n    type: git\n    version: main\n  - name: https://git.corbet.ch/corbet-infra/cswd.git\n    type: git\n";

    #[test]
    fn parses_name_and_version_pairs() {
        let pins = parse_requirements(SAMPLE);
        assert_eq!(pins.len(), 3);
        assert_eq!(pins[0].url, "https://git.example.org/org/cpmd.git");
        assert_eq!(pins[0].version, "5dc1f60d455dad9d396db47f7a8b4885445792e4");
        assert_eq!(pins[1].version, "main");
        assert_eq!(
            pins[2].version, "",
            "an entry without a version line has none"
        );
    }

    #[test]
    fn a_comment_line_is_not_an_entry() {
        let pins = parse_requirements("# - name: https://x/y.git\n#   version: main\n");
        assert!(pins.is_empty());
    }

    #[test]
    fn only_a_full_lowercase_commit_id_is_a_pin() {
        assert!(is_commit("5dc1f60d455dad9d396db47f7a8b4885445792e4"));
        assert!(!is_commit("main"));
        assert!(!is_commit(""));
        assert!(!is_commit("5dc1f60"), "an abbreviated id is not a pin");
        assert!(!is_commit("5DC1F60D455DAD9D396DB47F7A8B4885445792E4"));
        assert!(!is_commit("5dc1f60d455dad9d396db47f7a8b4885445792eg"));
    }

    #[test]
    fn the_default_playbook_is_the_pinned_collections_own() {
        assert_eq!(playbook_or_default(None), "corbet.cswd.seaweedfs_volume");
        assert_eq!(
            playbook_or_default(Some(String::new())),
            "corbet.cswd.seaweedfs_volume"
        );
        assert_eq!(playbook_or_default(Some("/x/y.yml".to_owned())), "/x/y.yml");
    }

    #[test]
    fn quoted_versions_are_unquoted() {
        let pins = parse_requirements("- name: u\n  version: \"abc\"\n");
        assert_eq!(pins[0].version, "abc");
    }
}
