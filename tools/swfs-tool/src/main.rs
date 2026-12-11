// SPDX-License-Identifier: LGPL-3.0-or-later
//! swfs-tool: rolling apply for the SeaweedFS cluster `cld`. Replaces
//! `tools/swfs-roll.sh` with the same flow, messages and exit codes.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;

use clap::{Parser, Subcommand};

mod identities;
mod parse;
mod roll;
mod runner;
mod secret;
mod sig;
mod time_util;
mod verify_s3;

use parse::{BoxInfo, parse_catalog, parse_eth0_ip, parse_host_ports, parse_master_list};
use roll::{Masters, RollConfig, run_roll};
use runner::{RealRunner, default_playbook, find_root, now_rfc3339};
use time_util::SystemClock;

#[derive(Parser)]
#[command(
    name = "swfs-tool",
    version,
    about = "rolling apply for the cld SeaweedFS cluster"
)]
struct Cli {
    /// Repo root (nearest parent of cwd holding catalog/cld.toml by default).
    #[arg(long, global = true)]
    root: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Judge a versitygw by its outcome: root ListBuckets, every owner's HeadBucket, dataset buckets are mounts of their own.
    VerifyS3 {
        /// TOML file with the declared buckets (see verify_s3::Config).
        #[arg(long)]
        config: PathBuf,
    },
    /// Every identity declared in swfs.yml must be in s3.json on every filer (read-only; exit 1 names the gaps).
    VerifyIdentities,
    /// Rolling apply of the volume playbook, one box at a time, each box followed by the cluster check.
    Roll {
        /// Pass --check to ansible (nothing changes); SWFS_ROLL_CHECK=1 too.
        #[arg(long)]
        check: bool,
        /// Boxes to roll, in order.
        #[arg(name = "BOX")]
        boxes: Vec<String>,
    },
}

fn resolve_root(flag: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(dir) = flag {
        if dir.join("catalog/cld.toml").is_file() {
            return Ok(dir);
        }
        return Err(format!(
            "no catalog/cld.toml under --root {}",
            dir.to_string_lossy()
        ));
    }
    let cwd = std::env::current_dir().map_err(|e| format!("cannot read cwd: {e}"))?;
    find_root(&cwd).ok_or_else(|| "no catalog/cld.toml in any parent directory".to_owned())
}

fn load_boxes(root: &std::path::Path) -> Result<BTreeMap<String, BoxInfo>, String> {
    let text = std::fs::read_to_string(root.join("catalog/cld.toml"))
        .map_err(|e| format!("cannot read catalog/cld.toml: {e}"))?;
    parse_catalog(&text)
}

/// Build `ip:http.grpc,...` from group_vars + host_vars + facts.
fn load_masters(root: &std::path::Path) -> Result<Masters, String> {
    let group_vars = std::fs::read_to_string(root.join("ansible/inventory/group_vars/swfs.yml"))
        .map_err(|e| format!("cannot read ansible/inventory/group_vars/swfs.yml: {e}"))?;
    let list = parse_master_list(&group_vars)?;
    let mut parts = Vec::with_capacity(list.len());
    for h in &list {
        let hv = std::fs::read_to_string(root.join(format!("ansible/inventory/host_vars/{h}.yml")))
            .map_err(|e| format!("cannot read ansible/inventory/host_vars/{h}.yml: {e}"))?;
        let (http, grpc) = parse_host_ports(&hv).map_err(|e| format!("{h}: {e}"))?;
        let facts = std::fs::read_to_string(root.join(format!("ansible/facts/{h}.json")))
            .map_err(|e| format!("cannot read ansible/facts/{h}.json: {e}"))?;
        let ip = parse_eth0_ip(&facts).map_err(|e| format!("{h}: {e}"))?;
        parts.push(format!("{ip}:{http}.{grpc}"));
    }
    let first = list[0].clone();
    let nvoters = list.len();
    Ok(Masters {
        first,
        nvoters,
        masters: parts.join(","),
    })
}

/// The cluster lock (`~/.local/state/swfs-tool/lock`, a directory): every
/// real roll takes it, fails when it exists, removes it when dropped.
struct CldLock(PathBuf);

impl CldLock {
    fn take() -> Result<Self, String> {
        let home = std::env::var("HOME").map_err(|_| "HOME is not set".to_owned())?;
        let dir = PathBuf::from(home).join(".local/state/swfs-tool/lock");
        if let Some(parent) = dir.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = std::fs::create_dir(&dir) {
            let owner = std::fs::read_to_string(dir.join("owner"))
                .unwrap_or_else(|_| "(no owner file)".to_owned());
            return Err(format!(
                "cluster lock {} not taken: {e}\nheld by:\n{}",
                dir.to_string_lossy(),
                owner.trim_end()
            ));
        }
        let host = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        let started = runner::now_rfc3339();
        // Arguments are boxes and flags only; credentials never reach argv.
        let args: Vec<String> = std::env::args().collect();
        let owner = format!(
            "tool: swfs-tool\nhost: {}\npid: {}\nstarted: {started}\ncmd: {}\n",
            host.trim(),
            std::process::id(),
            args.join(" ")
        );
        let lock = Self(dir.clone());
        std::fs::write(dir.join("owner"), owner)
            .map_err(|e| format!("cluster lock owner file: {e}"))?;
        Ok(lock)
    }
}

impl Drop for CldLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0.join("owner"));
        let _ = std::fs::remove_dir(&self.0);
    }
}

fn cmd_roll(root: &std::path::Path, targets: Vec<String>, check_flag: bool) -> i32 {
    if targets.is_empty() {
        eprintln!("usage: swfs-tool roll box-N [box-M ...]");
        return 2;
    }
    // SWFS_ROLL_CHECK=1 is an alias of --check (night maintenance sets it).
    let check = check_flag
        || std::env::var("SWFS_ROLL_CHECK")
            .map(|v| v == "1")
            .unwrap_or(false);
    let _lock = if check {
        None
    } else {
        match CldLock::take() {
            Ok(l) => Some(l),
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        }
    };
    let masters = match load_masters(root) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let boxes = match load_boxes(root) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if let Err(e) = runner::refresh_collections(&root.join("ansible"), &mut |s| println!("{s}")) {
        eprintln!("{e}");
        return 1;
    }
    let mut runner = RealRunner {
        ansible_dir: root.join("ansible"),
        playbook: default_playbook(),
    };
    let mut clock = SystemClock;
    let cfg = RollConfig::live();
    let now = || now_rfc3339();
    let mut stdout = |s: &str| println!("{s}");
    let mut stderr = |s: &str| eprintln!("{s}");
    let code = run_roll(
        &mut runner,
        &mut clock,
        &masters,
        &targets,
        check,
        &cfg,
        &now,
        &mut stdout,
        &mut stderr,
    );
    // A real roll that did not reach every box leaves identities missing on some filer: say so before "roll done" is believed.
    if code == 0 && !check {
        return identities_report(root, &boxes, &mut runner);
    }
    code
}

fn identities_report(root: &std::path::Path, boxes: &BTreeMap<String, BoxInfo>, runner: &mut RealRunner) -> i32 {
    let declared = match std::fs::read_to_string(root.join("ansible/inventory/group_vars/swfs.yml"))
        .map_err(|e| format!("cannot read swfs.yml: {e}"))
        .and_then(|t| identities::declared_identities(&t))
    {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let names: Vec<String> = boxes.keys().cloned().collect();
    let found = identities::identity_gaps(runner, &names, &declared);
    for g in &found.gaps {
        eprintln!("INCOMPLETE: {g}");
    }
    for u in &found.unreadable {
        eprintln!("UNREADABLE: {u}");
    }
    if !found.unreadable.is_empty() {
        eprintln!("STOP: the identities of the boxes named UNREADABLE could not be checked (ansible or the box did not answer); this is not a missing identity");
        1
    } else if !found.gaps.is_empty() {
        eprintln!("STOP: a declared S3 identity is missing on some filer; roll the boxes named above");
        1
    } else {
        println!("identities: {} declared, present on all {} boxes", declared.len(), names.len());
        0
    }
}

fn cmd_verify_identities(root: &std::path::Path) -> i32 {
    let boxes = match load_boxes(root) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    // a fresh worktree has no ansible/collections: without them ansible cannot read the inventory and answers nothing
    if !root.join("ansible/collections").is_dir()
        && let Err(e) = runner::refresh_collections(&root.join("ansible"), &mut |s| println!("{s}"))
    {
        eprintln!("{e}");
        return 1;
    }
    let mut runner = RealRunner {
        ansible_dir: root.join("ansible"),
        playbook: default_playbook(),
    };
    identities_report(root, &boxes, &mut runner)
}

fn main() {
    let cli = Cli::parse();
    let code = match cli.cmd {
        Cmd::VerifyS3 { config } => match std::fs::read_to_string(&config)
            .map_err(|e| format!("{}: {e}", config.display()))
            .and_then(|t| toml::from_str::<verify_s3::Config>(&t).map_err(|e| format!("{}: {e}", config.display())))
        {
            Ok(cfg) => verify_s3::run(&cfg, &mut |l| println!("{l}")),
            Err(e) => {
                eprintln!("{e}");
                2
            }
        },
        Cmd::VerifyIdentities => match resolve_root(cli.root) {
            Ok(root) => cmd_verify_identities(&root),
            Err(e) => {
                eprintln!("{e}");
                1
            }
        },
        Cmd::Roll { check, boxes } => match resolve_root(cli.root) {
            Ok(root) => cmd_roll(&root, boxes, check),
            Err(e) => {
                eprintln!("{e}");
                1
            }
        },
    };
    std::process::exit(code);
}
