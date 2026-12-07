// SPDX-License-Identifier: LGPL-3.0-or-later
//! The rolling apply: same order, messages and exit codes as the old
//! `tools/swfs-roll.sh`. Health checks and playbooks run through the
//! `Runner` trait, so tests script the whole roll
//! with fakes and zero sleeps.

use crate::parse::{ClusterStatus, parse_cluster_output, parse_recap};
use crate::runner::Runner;
use crate::time_util::Clock;

/// Tunables; production defaults mirror swfs-roll.sh, tests set zeros.
pub struct RollConfig {
    /// Health tries before giving up (20).
    pub tries: u32,
    /// Seconds between health tries (15).
    pub interval: f64,
    /// Seconds after each box before re-checking (30).
    pub post_box_sleep: f64,
}

impl RollConfig {
    pub fn live() -> Self {
        Self {
            tries: 20,
            interval: 15.0,
            post_box_sleep: 30.0,
        }
    }
}

#[cfg(test)]
impl RollConfig {
    pub fn instant() -> Self {
        Self {
            tries: 1,
            interval: 0.0,
            post_box_sleep: 0.0,
        }
    }
}

/// Resolved `seaweed_master_boxes`: the first box (weed shell runs there),
/// the voter count, and the `ip:http.grpc,...` master list.
pub struct Masters {
    pub first: String,
    pub nvoters: usize,
    pub masters: String,
}

/// The probe command. The weed binary is the one the box's master unit runs, read from the unit's `ExecStart=` (the role installs one directory per
/// version and a retired version is deleted by exact path): no version literal lives here, so a roll can neither run a retired binary nor outlive a
/// version bump. When the unit cannot be read the command prints nothing and the check fails closed (`cluster: filers= ...`).
pub fn cluster_cmd(masters: &str) -> String {
    format!(
        "W=$(sed -n 's/^ExecStart=\\(.*\\/weed\\) .*/\\1/p' ~/.config/systemd/user/seaweed-master.service | head -1); \
         [ -x \"$W\" ] && printf 'cluster.ps\\ncluster.raft.ps\\n' | \"$W\" shell -master={} 2>&1",
        masters
    )
}

/// Weed-shell probe, exactly like the shell's `cluster_ok()`: runs
/// `printf 'cluster.ps\ncluster.raft.ps\n' | .../weed shell -master=...`
/// on FIRST, prints the `cluster: ...` line, true iff 7/7/NVOTERS.
pub fn cluster_ok<R: Runner>(runner: &mut R, masters: &Masters, out: &mut dyn FnMut(&str)) -> bool {
    let cmd = cluster_cmd(&masters.masters);
    let raw = runner.ansible_shell(&masters.first, &cmd);
    let st: ClusterStatus = parse_cluster_output(&raw);
    out(&st.report(masters.nvoters));
    st.is_healthy(masters.nvoters)
}

/// Up to `tries` attempts, `interval` apart, until `cluster_ok`.
pub fn wait_healthy<R: Runner, C: Clock>(
    runner: &mut R,
    clock: &mut C,
    masters: &Masters,
    cfg: &RollConfig,
    out: &mut dyn FnMut(&str),
) -> bool {
    for _ in 0..cfg.tries {
        if cluster_ok(runner, masters, out) {
            return true;
        }
        clock.sleep(cfg.interval);
    }
    false
}

fn print_playbook_lines(output: &str, out: &mut dyn FnMut(&str)) {
    // Like `grep -E 'ok=|FAILED|fatal'` plus the role's `restarted: <svc>`
    // report lines (cswd): only the condensed lines.
    for line in output.lines() {
        if line.contains("ok=")
            || line.contains("FAILED")
            || line.contains("fatal")
            || line.contains("restarted: ")
        {
            out(line);
        }
    }
}

/// The roll. `now` supplies the `== box <time>` stamp. Returns the process exit code. The wide signature
/// keeps every roll input explicit for the tests.
#[allow(clippy::too_many_arguments)]
pub fn run_roll<R: Runner, C: Clock>(
    runner: &mut R,
    clock: &mut C,
    masters: &Masters,
    targets: &[String],
    check: bool,
    cfg: &RollConfig,
    now: &dyn Fn() -> String,
    out: &mut dyn FnMut(&str),
    err: &mut dyn FnMut(&str),
) -> i32 {
    if !wait_healthy(runner, clock, masters, cfg, out) {
        err("not healthy before the roll; nothing changed");
        return 1;
    }
    let mut worst_failed = 0u32;
    let mut worst_unreachable = 0u32;
    let mut saw_recap = false;
    for target in targets {
        out(&format!("== {target} {}", now()));
        let raw = runner.playbook(target, check);
        print_playbook_lines(&raw, out);
        let exposed = runner.secret_modes(target);
        if !exposed.is_empty() {
            for l in exposed.lines() {
                err(&format!("{target}: {l}"));
            }
            err(&format!("STOP: a credential file or the home of {target} is readable beyond its account"));
            return 1;
        }
        if !check {
            // A real roll stops at the first box whose play did not end clean (2026-11-04: all seven plays failed and the run still ended "roll done", exit 0).
            match parse_recap(&raw) {
                Some(recap) if recap.failed == 0 && recap.unreachable == 0 => {}
                _ => {
                    err(&format!("STOP: the play on {target} did not end clean (failed, unreachable or no recap line); the following boxes are not touched"));
                    return 1;
                }
            }
        }
        if check {
            match parse_recap(&raw) {
                Some(recap) => {
                    saw_recap = true;
                    out(&format!("changed={}", recap.changed));
                    worst_failed = worst_failed.max(recap.failed);
                    worst_unreachable = worst_unreachable.max(recap.unreachable);
                }
                None => {
                    // No recap line at all: treat like a failed run.
                    saw_recap = true;
                    worst_failed = worst_failed.max(1);
                }
            }
        }
        clock.sleep(cfg.post_box_sleep);
        if !wait_healthy(runner, clock, masters, cfg, out) {
            err(&format!("STOP: cluster not healthy after {target}"));
            return 1;
        }
    }
    if check && (worst_failed > 0 || worst_unreachable > 0 || !saw_recap) {
        return 1;
    }
    out("roll done");
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::fake::FakeRunner;
    use crate::time_util::FakeClock;

    const HEALTHY: &str = "* filers 7\n* volume servers 7\nraft cluster has 2 voters\n";
    const SICK: &str = "* filers 6\n* volume servers 7\nraft cluster has 2 voters\n";

    fn masters() -> Masters {
        Masters {
            first: "box-0".to_owned(),
            nvoters: 2,
            masters: "1.2.3.4:1.2,5.6.7.8:3.4".to_owned(),
        }
    }

    struct Fixture {
        runner: FakeRunner,
        clock: FakeClock,
        outs: Vec<String>,
        errs: Vec<String>,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                runner: FakeRunner::default(),
                clock: FakeClock::default(),
                outs: vec![],
                errs: vec![],
            }
        }

        fn run(&mut self, targets: &[String], check: bool) -> i32 {
            let cfg = RollConfig::instant();
            let now = || "2026-10-27T12:00:00+00:00".to_owned();
            let outs = &mut self.outs;
            let errs = &mut self.errs;
            run_roll(
                &mut self.runner,
                &mut self.clock,
                &masters(),
                targets,
                check,
                &cfg,
                &now,
                &mut |s| outs.push(s.to_owned()),
                &mut |s| errs.push(s.to_owned()),
            )
        }
    }

    fn playbook_ok(changed: u32) -> String {
        format!(
            "TASK [volume] ***\nchanged: [box-0]\nPLAY RECAP ***\n\
             box-0 : ok=4 changed={changed} unreachable=0 failed=0 skipped=0\n"
        )
    }

    #[test]
    fn real_roll_stops_at_a_failed_play() {
        let mut f = Fixture::new();
        f.runner.shell_outputs = [HEALTHY, HEALTHY].map(str::to_owned).into();
        f.runner.playbook_outputs = vec![
            "PLAY RECAP ***\ncld-0 : ok=7 changed=0 unreachable=0 failed=1 skipped=0\n".to_owned(),
            playbook_ok(0),
        ]
        .into();
        let targets = ["box-0".to_owned(), "box-1".to_owned()];
        assert_eq!(f.run(&targets, false), 1);
        assert_eq!(f.runner.playbook_calls, vec![("box-0".to_owned(), false)]);
        assert!(f.errs.iter().any(|l| l.starts_with("STOP: the play on box-0")));
    }

    #[test]
    fn healthy_path_rolls_two_boxes_in_order() {
        let mut f = Fixture::new();
        f.runner.shell_outputs = [HEALTHY, HEALTHY, HEALTHY].map(str::to_owned).into();
        f.runner.playbook_outputs = vec![playbook_ok(0), playbook_ok(0)].into();
        let targets = ["box-0".to_owned(), "box-1".to_owned()];
        assert_eq!(f.run(&targets, false), 0);
        assert_eq!(
            f.runner.playbook_calls,
            vec![("box-0".to_owned(), false), ("box-1".to_owned(), false)]
        );
        assert!(f.outs.iter().any(|l| l.starts_with("== box-0 ")));
        assert!(f.outs.iter().any(|l| l.starts_with("== box-1 ")));
        assert_eq!(f.outs.last().map(String::as_str), Some("roll done"));
        assert!(f.errs.is_empty());
        // Shell probe always runs on FIRST with the weed command.
        assert!(
            f.runner
                .shell_calls
                .iter()
                .all(|(h, c)| h == "box-0"
                    && c.contains("shell -master=1.2.3.4:1.2,5.6.7.8:3.4"))
        );
    }

    #[test]
    fn exposed_secret_stops_the_roll() {
        let mut f = Fixture::new();
        f.runner.shell_outputs = [HEALTHY, HEALTHY].map(str::to_owned).into();
        f.runner.playbook_outputs = [playbook_ok(0), playbook_ok(0)].into();
        f.runner.secret_outputs = ["BAD 640 /home/x/.seaweedfs/s3.json".to_owned()].into();
        assert_eq!(f.run(&["box-0".to_owned(), "box-1".to_owned()], false), 1);
        assert_eq!(f.runner.playbook_calls.len(), 1);
        assert!(f.errs.iter().any(|l| l.starts_with("STOP: a credential file")));
        assert!(f.errs.iter().any(|l| l.contains("s3.json")));
    }

    #[test]
    fn unhealthy_before_roll_changes_nothing() {
        let mut f = Fixture::new();
        f.runner.shell_outputs = [SICK].map(str::to_owned).into();
        let targets = ["box-0".to_owned()];
        assert_eq!(f.run(&targets, false), 1);
        assert!(f.runner.playbook_calls.is_empty());
        assert_eq!(f.errs, vec!["not healthy before the roll; nothing changed"]);
    }

    #[test]
    fn unhealthy_after_box1_stops_before_box2() {
        let mut f = Fixture::new();
        f.runner.shell_outputs = [HEALTHY, SICK].map(str::to_owned).into();
        f.runner.playbook_outputs = vec![playbook_ok(0)].into();
        // Pre-roll healthy; the check after box 1 fails.
        let targets = ["box-0".to_owned(), "box-1".to_owned()];
        assert_eq!(f.run(&targets, false), 1);
        assert_eq!(f.runner.playbook_calls.len(), 1);
        assert_eq!(f.errs, vec!["STOP: cluster not healthy after box-0"]);
        assert!(!f.outs.contains(&"roll done".to_owned()));
    }

    #[test]
    fn check_mode_passes_check_and_prints_changed() {
        let mut f = Fixture::new();
        f.runner.shell_outputs = [HEALTHY, HEALTHY].map(str::to_owned).into();
        f.runner.playbook_outputs = vec![playbook_ok(1)].into();
        let targets = ["box-0".to_owned()];
        assert_eq!(f.run(&targets, true), 0);
        assert_eq!(f.runner.playbook_calls, vec![("box-0".to_owned(), true)]);
        assert!(f.outs.contains(&"changed=1".to_owned()));
        assert_eq!(f.outs.last().map(String::as_str), Some("roll done"));
    }

    #[test]
    fn check_mode_fails_on_failed_recap() {
        let mut f = Fixture::new();
        f.runner.shell_outputs = [HEALTHY, HEALTHY].map(str::to_owned).into();
        f.runner.playbook_outputs =
            ["box-0 : ok=4 changed=0 unreachable=0 failed=1 skipped=0\n".to_owned()].into();
        let targets = ["box-0".to_owned()];
        assert_eq!(f.run(&targets, true), 1);
        assert!(!f.outs.contains(&"roll done".to_owned()));
    }

    #[test]
    fn only_condensed_playbook_lines_print() {
        let mut f = Fixture::new();
        f.runner.shell_outputs = [HEALTHY, HEALTHY].map(str::to_owned).into();
        f.runner.playbook_outputs = [
            "noise line\n  msg: 'restarted: s3'\nFAILED thing\nfatal: x\ncld-0 : ok=4 changed=0 unreachable=0 failed=0 skipped=0\n"
                .to_owned(),
        ]
        .into();
        let targets = ["box-0".to_owned()];
        assert_eq!(f.run(&targets, false), 0);
        assert!(!f.outs.iter().any(|l| l == "noise line"));
        assert!(f.outs.iter().any(|l| l.contains("FAILED thing")));
        assert!(f.outs.iter().any(|l| l.contains("restarted: s3")));
    }

    #[test]
    fn cluster_cmd_has_no_version_literal_and_runs_the_binary_of_the_master_unit() {
        let cmd = cluster_cmd("1.2.3.4:5.6");
        assert!(!cmd.contains("weed-4"), "no weed version path may be hard-coded: {cmd}");
        assert!(cmd.contains("seaweed-master.service"));

        // Run it for real in a throw-away HOME: the unit names a fake weed in a made-up version directory.
        let dir = std::env::temp_dir().join(format!("swfs-tool-cmd-{}", std::process::id()));
        let unit_dir = dir.join(".config/systemd/user");
        let bin_dir = dir.join("cold/bin/weed-9.99-test");
        std::fs::create_dir_all(&unit_dir).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        let weed = bin_dir.join("weed");
        std::fs::write(&weed, "#!/bin/sh\ncat >/dev/null\necho \"fake-weed $*\"\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&weed, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(
            unit_dir.join("seaweed-master.service"),
            format!("[Service]\nExecStart={} -logtostderr master -telemetry=false \\\n  -mdir=x\n", weed.display()),
        )
        .unwrap();
        let out = std::process::Command::new("sh").arg("-c").arg(&cmd).env("HOME", &dir).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(text.contains("fake-weed shell -master=1.2.3.4:5.6"), "got: {text}");

        // A unit that cannot be read: nothing is printed (the check then fails closed).
        std::fs::remove_file(unit_dir.join("seaweed-master.service")).unwrap();
        let out = std::process::Command::new("sh").arg("-c").arg(&cmd).env("HOME", &dir).output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).trim().is_empty());
        // exact clean-up of what this test made, no recursive delete
        let _ = std::fs::remove_file(&weed);
        for d in [bin_dir.clone(), dir.join("cold/bin"), dir.join("cold"), unit_dir.clone(), dir.join(".config/systemd"), dir.join(".config"), dir.clone()] {
            let _ = std::fs::remove_dir(d);
        }
    }

}
