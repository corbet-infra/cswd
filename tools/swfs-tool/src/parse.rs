// SPDX-License-Identifier: LGPL-3.0-or-later
//! Pure parsers for the three hand-read file shapes (no YAML crate: each
//! file contributes one line or two `key: value` lines) plus the weed-shell
//! cluster output and the ansible recap line. All network- and
//! process-free so unit tests cover them.

use std::collections::BTreeMap;

use serde::Deserialize;

/// One S3 gateway of the cld cluster, from `catalog/cld.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoxInfo {
    pub ipv4: String,
    pub s3_port: u16,
}

#[derive(Debug, Deserialize)]
struct Catalog {
    #[serde(rename = "box")]
    boxes: BTreeMap<String, BoxEntry>,
}

#[derive(Debug, Deserialize)]
struct BoxEntry {
    ipv4: String,
    s3_port: u16,
}

/// Parse `catalog/cld.toml`, keeping only the tables that carry an S3
/// gateway (`ipv4` + `s3_port`); other box tables are ignored.
pub fn parse_catalog(text: &str) -> Result<BTreeMap<String, BoxInfo>, String> {
    let catalog: Catalog = toml::from_str(text).map_err(|e| format!("catalog/cld.toml: {e}"))?;
    let mut out = BTreeMap::new();
    for (name, entry) in catalog.boxes {
        out.insert(
            name,
            BoxInfo {
                ipv4: entry.ipv4,
                s3_port: entry.s3_port,
            },
        );
    }
    if out.is_empty() {
        return Err("catalog/cld.toml: no [box.*] tables".to_owned());
    }
    Ok(out)
}

/// Read the one-line flow list `seaweed_master_boxes: [box-0, ...]` from
/// `ansible/inventory/group_vars/swfs.yml`.
pub fn parse_master_list(text: &str) -> Result<Vec<String>, String> {
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("seaweed_master_boxes:") {
            let open = t
                .find('[')
                .ok_or("swfs.yml: seaweed_master_boxes is not a flow list")?;
            let close = t
                .rfind(']')
                .ok_or("swfs.yml: seaweed_master_boxes list not closed")?;
            if close < open {
                return Err("swfs.yml: seaweed_master_boxes list not closed".to_owned());
            }
            let names: Vec<String> = t[open + 1..close]
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            if names.is_empty() {
                return Err("swfs.yml: seaweed_master_boxes is empty".to_owned());
            }
            return Ok(names);
        }
    }
    Err("swfs.yml: seaweed_master_boxes not found".to_owned())
}

/// Read `seaweed_master_http_port` / `seaweed_master_grpc_port` from a
/// `ansible/inventory/host_vars/<box>.yml` file. Returns (http, grpc).
pub fn parse_host_ports(text: &str) -> Result<(u16, u16), String> {
    let mut http: Option<u16> = None;
    let mut grpc: Option<u16> = None;
    for line in text.lines() {
        let t = line.trim();
        for (key, slot) in [
            ("seaweed_master_http_port:", &mut http),
            ("seaweed_master_grpc_port:", &mut grpc),
        ] {
            if let Some(rest) = t.strip_prefix(key) {
                let v: u16 = rest
                    .trim()
                    .parse()
                    .map_err(|_| format!("host_vars: bad {key} value {rest:?}"))?;
                *slot = Some(v);
            }
        }
    }
    match (http, grpc) {
        (Some(h), Some(g)) => Ok((h, g)),
        _ => Err(
            "host_vars: missing seaweed_master_http_port or seaweed_master_grpc_port".to_owned(),
        ),
    }
}

/// Read the eth0 address from `ansible/facts/<box>.json`:
/// `network.addresses[]` entry with `dev == "eth0"`, part before `/` in `cidr`.
pub fn parse_eth0_ip(text: &str) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("facts json: {e}"))?;
    let addrs = v
        .pointer("/network/addresses")
        .and_then(serde_json::Value::as_array)
        .ok_or("facts json: network.addresses missing")?;
    for a in addrs {
        if a.pointer("/dev").and_then(serde_json::Value::as_str) != Some("eth0") {
            continue;
        }
        let cidr = a
            .pointer("/cidr")
            .and_then(serde_json::Value::as_str)
            .ok_or("facts json: eth0 entry has no cidr")?;
        let ip = cidr.split('/').next().unwrap_or("");
        if ip.is_empty() {
            return Err("facts json: eth0 cidr is empty".to_owned());
        }
        return Ok(ip.to_owned());
    }
    Err("facts json: no eth0 address".to_owned())
}

/// Parsed `weed shell` output: (filers, volume servers, raft voters).
/// Filers and volume servers take the LAST matching line (like `tail -1`),
/// raft voters the FIRST (like the bare `awk` over all matches).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClusterStatus {
    pub filers: Option<u32>,
    pub volume_servers: Option<u32>,
    pub raft: Option<u32>,
}

fn trailing_number(line: &str) -> Option<u32> {
    line.split_whitespace().last()?.parse().ok()
}

/// Parse one `weed shell` transcript. `None` fields print as empty, exactly
/// like the shell's empty `$f`/`$v`/`$r` variables.
pub fn parse_cluster_output(output: &str) -> ClusterStatus {
    let mut st = ClusterStatus {
        filers: None,
        volume_servers: None,
        raft: None,
    };
    for line in output.lines() {
        let t = line.trim();
        // `* filers 7`, anchored like the shell's `^\* filers [0-9]+`.
        if let Some(rest) = t.strip_prefix("* filers ") {
            if rest.trim().chars().all(|c| c.is_ascii_digit()) && !rest.trim().is_empty() {
                st.filers = rest.trim().parse().ok();
            }
        } else if let Some(rest) = t.strip_prefix("* volume servers ") {
            if rest.trim().chars().all(|c| c.is_ascii_digit()) && !rest.trim().is_empty() {
                st.volume_servers = rest.trim().parse().ok();
            }
        } else if st.raft.is_none() {
            // Unanchored like the shell's `raft cluster has [0-9]+` grep.
            if let Some(pos) = t.find("raft cluster has ") {
                let rest = t[pos + "raft cluster has ".len()..]
                    .split_whitespace()
                    .next();
                if let Some(num) = rest {
                    st.raft = trailing_number(num);
                }
            }
        }
    }
    st
}

impl ClusterStatus {
    /// Healthy iff filers == 7, volume servers == 7, raft == NVOTERS.
    pub fn is_healthy(&self, nvoters: usize) -> bool {
        self.filers == Some(7)
            && self.volume_servers == Some(7)
            && self.raft == Some(nvoters as u32)
    }

    /// `cluster: filers=F volume_servers=V raft=R (want 7/7/N)`, empty for
    /// unknown counts just like the shell prints empty variables.
    pub fn report(&self, nvoters: usize) -> String {
        let show = |v: Option<u32>| v.map(|n| n.to_string()).unwrap_or_default();
        format!(
            "cluster: filers={} volume_servers={} raft={} (want 7/7/{nvoters})",
            show(self.filers),
            show(self.volume_servers),
            show(self.raft)
        )
    }
}

/// One ansible recap: `host : ok=N changed=N unreachable=N failed=N ...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Recap {
    pub changed: u32,
    pub failed: u32,
    pub unreachable: u32,
}

fn token_value(line: &str, key: &str) -> Option<u32> {
    for tok in line.split_whitespace() {
        if let Some(rest) = tok.strip_prefix(key) {
            let num: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !num.is_empty() && rest.len() == num.len() {
                return num.parse().ok();
            }
        }
    }
    None
}

/// Find the recap line (the `ok=` line) in filtered playbook output and
/// read `changed=` / `failed=` / `unreachable=` from it.
pub fn parse_recap(output: &str) -> Option<Recap> {
    for line in output.lines() {
        if !line.contains("ok=") {
            continue;
        }
        if let (Some(changed), Some(failed), Some(unreachable)) = (
            token_value(line, "changed="),
            token_value(line, "failed="),
            token_value(line, "unreachable="),
        ) {
            return Some(Recap {
                changed,
                failed,
                unreachable,
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const CATALOG: &str = r#"
[cluster]
name = "cld"

[box.box-0]
ipv4 = "185.148.0.85"
s3_port = 2965

[box.box-3]
ipv4 = "185.148.1.75"
s3_port = 29704
"#;

    #[test]
    fn catalog_parses_gateways() {
        let boxes = parse_catalog(CATALOG).expect("parse");
        assert_eq!(boxes.len(), 2);
        assert_eq!(
            boxes["box-0"],
            BoxInfo {
                ipv4: "185.148.0.85".to_owned(),
                s3_port: 2965,
            }
        );
        assert_eq!(boxes["box-3"].s3_port, 29704);
    }

    #[test]
    fn catalog_rejects_garbage() {
        assert!(parse_catalog("not toml [[[").is_err());
        assert!(parse_catalog("[cluster]\nname=\"x\"\n").is_err());
    }

    #[test]
    fn master_list_flow_shape() {
        let yml = "foo: 1\nseaweed_master_boxes: [box-0, box-1, box-2]\nbar: 2\n";
        assert_eq!(
            parse_master_list(yml).expect("parse"),
            vec!["box-0", "box-1", "box-2"]
        );
    }

    #[test]
    fn master_list_missing_is_error() {
        assert!(parse_master_list("seaweed_master_enable: true\n").is_err());
        assert!(parse_master_list("seaweed_master_boxes: []\n").is_err());
    }

    #[test]
    fn host_ports_shape() {
        let yml = "# comment\nseaweed_grpc_port: 23954\nseaweed_master_http_port: 23955\nseaweed_master_grpc_port: 9646\n";
        assert_eq!(parse_host_ports(yml).expect("parse"), (23955, 9646));
    }

    #[test]
    fn host_ports_missing_is_error() {
        assert!(parse_host_ports("seaweed_master_http_port: 1\n").is_err());
        assert!(parse_host_ports("seaweed_master_http_port: abc\n").is_err());
    }

    #[test]
    fn eth0_ip_from_facts() {
        let json = r#"{"network": {"addresses": [
            {"cidr": "127.0.0.1/8", "dev": "lo"},
            {"cidr": "185.148.0.85/26", "dev": "eth0"},
            {"cidr": "10.8.0.1/24", "dev": "tun0"}]}}"#;
        assert_eq!(parse_eth0_ip(json).expect("parse"), "185.148.0.85");
    }

    #[test]
    fn eth0_ip_missing_is_error() {
        assert!(parse_eth0_ip("{}").is_err());
        let json = r#"{"network": {"addresses": [{"cidr": "127.0.0.1/8", "dev": "lo"}]}}"#;
        assert!(parse_eth0_ip(json).is_err());
        assert!(parse_eth0_ip("not json").is_err());
    }

    const WEED_OK: &str = "\
> cluster.ps
* filers 7
* volume servers 7
> cluster.raft.ps
raft cluster has 7 voters
";

    #[test]
    fn cluster_ok_parses() {
        let st = parse_cluster_output(WEED_OK);
        assert_eq!(
            st,
            ClusterStatus {
                filers: Some(7),
                volume_servers: Some(7),
                raft: Some(7),
            }
        );
        assert!(st.is_healthy(7));
        assert!(!st.is_healthy(3));
        assert_eq!(
            st.report(7),
            "cluster: filers=7 volume_servers=7 raft=7 (want 7/7/7)"
        );
    }

    #[test]
    fn cluster_takes_last_filers_first_raft() {
        let out = "* filers 6\n* filers 7\n* volume servers 5\n* volume servers 7\n\
                   raft cluster has 3 voters\nraft cluster has 7 voters\n";
        let st = parse_cluster_output(out);
        assert_eq!(st.filers, Some(7));
        assert_eq!(st.volume_servers, Some(7));
        assert_eq!(st.raft, Some(3));
    }

    #[test]
    fn cluster_garbage_is_unhealthy_with_empty_fields() {
        let st = parse_cluster_output("connection refused\n");
        assert!(!st.is_healthy(7));
        assert_eq!(
            st.report(7),
            "cluster: filers= volume_servers= raft= (want 7/7/7)"
        );
    }

    #[test]
    fn recap_parses_changed() {
        let out = "TASK [x] ***\nchanged: [box-0]\ncld-0 : ok=5 changed=1 unreachable=0 failed=0 skipped=0\n";
        assert_eq!(
            parse_recap(out),
            Some(Recap {
                changed: 1,
                failed: 0,
                unreachable: 0,
            })
        );
    }

    #[test]
    fn recap_missing_is_none() {
        assert_eq!(parse_recap("FAILED xyz\n"), None);
        assert_eq!(parse_recap(""), None);
    }

    /// Regression against a fleet checkout's real files (local files only, no
    /// network/processes). The crate sits in `tools/swfs-tool` of such a checkout; where
    /// the catalog is not beside it (this repository on its own) the test has nothing to read and returns.
    #[test]
    fn real_repo_files_parse() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../catalog/cld.toml");
        let Ok(text) = std::fs::read_to_string(&root) else { return };
        let boxes = parse_catalog(&text).expect("catalog parses");
        assert_eq!(boxes.len(), 7);
        assert!(boxes.contains_key("box-0"));

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let group = std::fs::read_to_string(root.join("ansible/inventory/group_vars/swfs.yml"))
            .expect("group_vars exists");
        let masters = parse_master_list(&group).expect("master list parses");
        assert_eq!(masters.len(), 7);
        assert_eq!(masters[0], "box-0");
        for h in &masters {
            let hv =
                std::fs::read_to_string(root.join(format!("ansible/inventory/host_vars/{h}.yml")))
                    .expect("host_vars exists");
            let (http, grpc) = parse_host_ports(&hv).expect("ports parse");
            assert!(http > 0 && grpc > 0);
            let facts = std::fs::read_to_string(root.join(format!("ansible/facts/{h}.json")))
                .expect("facts exist");
            let ip = parse_eth0_ip(&facts).expect("eth0 parses");
            assert!(!ip.is_empty());
        }
    }

    #[test]
    fn real_cluster_ps_and_raft_ps_output_of_weed_4_51_cw2_is_healthy_7_7_7() {
        // The relevant lines of the real transcript of `cluster.ps` + `cluster.raft.ps` from box-0 on 2026-11-18 (weed 4.51-cw2): one Leader and six Voters make 7 servers.
        let t = "* s3 servers 7\n  * 185.148.0.221:10710 (30GB 4.51 153ab668c997-cw2)\n* filers 7\n  * 185.148.1.21:7767.16949 (30GB 4.51 153ab668c997-cw2) 2026-11-18 03:19:43 +0000 UTC\n* filer 185.148.1.21:7767.16949 metadata sync time\n    185.148.0.241:34090.37906: 2026-11-18 05:56:48 +0000 UTC\n* volume servers 7\n  * 185.148.0.85:12270 (30GB)\nthe raft cluster has 7 servers\n  * 185.148.0.85:23955.9646 185.148.0.85:9646 (Leader)\n  * 185.148.1.75:29797.11535 185.148.1.75:11535 (Voter)\n";
        let st = parse_cluster_output(t);
        assert_eq!((st.filers, st.volume_servers, st.raft), (Some(7), Some(7), Some(7)));
        assert!(st.is_healthy(7));
    }

}
