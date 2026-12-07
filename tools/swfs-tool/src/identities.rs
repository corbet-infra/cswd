// SPDX-License-Identifier: LGPL-3.0-or-later
//! Declared S3 identities against the identities every filer really holds.
//!
//! A bucket-scoped identity (`seaweed_s3_app_identities` in `ansible/inventory/group_vars/swfs.yml`) only exists on the boxes a roll has
//! reached. A volume whose identity is missing on one filer fails there with 403/InvalidAccessKeyId (2026-10-29: `jfs-app` on
//! three of seven boxes). `swfs-tool roll` ends with this check and `swfs-tool verify-identities` runs it alone.

use crate::runner::Runner;

/// Names in the `seaweed_s3_app_identities:` list of swfs.yml (lines `  - { name: jfs-x, bucket: ...}`).
pub fn declared_identities(text: &str) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    let mut inside = false;
    let mut empty_declared = false;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("seaweed_s3_app_identities:") {
            inside = true;
            // `seaweed_s3_app_identities: []` is a declaration: no per-volume identity (cld holds no volume since 2026-11-25), not a parse error
            empty_declared = value.trim_start().starts_with("[]");
            if empty_declared {
                break;
            }
            continue;
        }
        if !inside {
            continue;
        }
        let t = line.trim_start();
        if t.starts_with('#') || t.is_empty() {
            continue;
        }
        if !t.starts_with("- {") {
            break;
        }
        let rest = t
            .split("name:")
            .nth(1)
            .ok_or_else(|| format!("identity line without a name: {line}"))?;
        let name = rest.split(',').next().unwrap_or("").trim().trim_matches('"');
        if name.is_empty() {
            return Err(format!("identity line with an empty name: {line}"));
        }
        names.push(name.to_owned());
    }
    if names.is_empty() && !empty_declared {
        return Err("no identities found under seaweed_s3_app_identities (parse error?)".to_owned());
    }
    Ok(names)
}

/// Run on the box: the identity names of its s3.json, one `"name": "x"` per line.
pub const IDENTITY_NAMES_CMD: &str = "grep -o '\"name\": *\"[^\"]*\"' ~/.seaweedfs/s3.json";

fn names_in(output: &str) -> Vec<String> {
    output
        .lines()
        .filter(|l| l.trim_start().starts_with("\"name\""))
        .filter_map(|l| l.split('"').nth(3).map(str::to_owned))
        .collect()
}

/// What the check found: `gaps` are declared identities some READABLE box lacks (`jfs-x missing on box-1, box-3`); `unreadable` are boxes
/// whose s3.json could not be read at all (no identity names came back, e.g. ansible could not run: that says nothing about identities).
#[derive(Debug, Default, PartialEq)]
pub struct Findings {
    pub gaps: Vec<String>,
    pub unreadable: Vec<String>,
}

pub fn identity_gaps<R: Runner>(runner: &mut R, boxes: &[String], declared: &[String]) -> Findings {
    let mut missing: Vec<(String, Vec<String>)> = declared.iter().map(|d| (d.clone(), Vec::new())).collect();
    let mut unreadable = Vec::new();
    for b in boxes {
        let output = runner.ansible_shell(b, IDENTITY_NAMES_CMD);
        let have = names_in(&output);
        // every healthy s3.json holds at least the admin identity `jfs`
        if have.is_empty() {
            let detail = output.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("no output");
            unreadable.push(format!("{b}: {}", detail.chars().take(160).collect::<String>()));
            continue;
        }
        for (name, boxes_lacking) in &mut missing {
            if !have.contains(name) {
                boxes_lacking.push(b.clone());
            }
        }
    }
    Findings {
        gaps: missing
            .into_iter()
            .filter(|(_, l)| !l.is_empty())
            .map(|(n, l)| format!("{n} missing on {}", l.join(", ")))
            .collect(),
        unreadable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::fake::FakeRunner;

    const YML: &str = "seaweed_x: 1\nseaweed_s3_app_identities:\n  # the apps\n  - { name: jfs-a, bucket: jfs-a, sops_file: f }\n  - { name: jfs-b, bucket: jfs-b }\nother: 2\n  - { name: not-this }\n";

    #[test]
    fn an_explicitly_empty_list_declares_no_identity() {
        let yml = "a: 1\nseaweed_s3_app_identities: []\nb: 2\n";
        assert_eq!(declared_identities(yml), Ok(vec![]));
        assert!(declared_identities("a: 1\n").is_err());
    }

    #[test]
    fn declared_names_stop_at_the_next_key() {
        assert_eq!(declared_identities(YML).unwrap(), vec!["jfs-a", "jfs-b"]);
        assert!(declared_identities("a: 1\n").is_err());
    }

    #[test]
    fn gaps_name_the_boxes_that_lack_an_identity() {
        let mut r = FakeRunner::default();
        r.shell_outputs = [
            "\"name\": \"jfs\"\n\"name\": \"jfs-a\"\n\"name\": \"jfs-b\"\n",
            "\"name\": \"jfs\"\n\"name\": \"jfs-a\"\n",
            "",
        ]
        .map(str::to_owned)
        .into();
        let boxes: Vec<String> = ["box-0", "box-1", "box-2"].map(str::to_owned).into();
        let f = identity_gaps(&mut r, &boxes, &["jfs-a".to_owned(), "jfs-b".to_owned()]);
        assert_eq!(f.gaps, vec!["jfs-b missing on box-1"]);
        assert_eq!(f.unreadable, vec!["box-2: no output"]);
    }

    #[test]
    fn complete_rollout_has_no_gaps() {
        let mut r = FakeRunner::default();
        r.shell_outputs = ["\"name\": \"jfs-a\"\n"; 2].map(str::to_owned).into();
        assert_eq!(identity_gaps(&mut r, &["box-0".to_owned(), "box-1".to_owned()], &["jfs-a".to_owned()]), Findings::default());
    }

    #[test]
    fn an_ansible_that_cannot_run_is_unreadable_not_missing() {
        // 2026-10-29 (O111): a worktree without ansible/collections made every box answer with an error; every identity read as missing everywhere
        let mut r = FakeRunner::default();
        r.shell_outputs = ["[WARNING]: Could not match supplied host pattern, ignoring: box-0\n"; 2].map(str::to_owned).into();
        let f = identity_gaps(&mut r, &["box-0".to_owned(), "box-1".to_owned()], &["jfs-a".to_owned()]);
        assert!(f.gaps.is_empty());
        assert_eq!(f.unreadable.len(), 2);
        assert!(f.unreadable[0].starts_with("box-0: [WARNING]"));
    }
}
