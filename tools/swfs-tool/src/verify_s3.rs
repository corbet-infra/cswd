// SPDX-License-Identifier: LGPL-3.0-or-later
//! `verify-s3`: judge a versitygw by its OUTCOME, not by what its reconcile hook printed.
//!
//! For a declared list of buckets it checks (1) the root credential lists them all (S3 ListBuckets), (2) every bucket with its own
//! identity answers HeadBucket for that identity, (3) every bucket that is declared a ZFS dataset is a mount of its own (its device
//! differs from the data directory's), because a bucket that is only a plain directory on the parent dataset escapes its own
//! snapshots and backups (OPS-QUEUE O84). Exit 0 and a refreshed stamp file only when all of it holds. Credentials come from
//! Kubernetes Secrets through kubectl and never reach an argument list, a log line or an error message.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde::Deserialize;

use crate::secret::Secret;
use crate::sig::sign;
use crate::time_util::{now_stamps, unix_from_rfc3339};

#[derive(Deserialize)]
pub struct Config {
    /// "namespace/service" of the gateway (its ClusterIP and first port are read through kubectl).
    pub service: String,
    /// Secret (same namespace) holding `access_key` and `secret_key` of the root credential.
    pub root_secret: String,
    /// The bucket root on this host (hostPath of the gateway).
    pub data_dir: String,
    /// A bare epoch (the format of nixbackup.monitor's `stampfile`), written only when everything holds.
    pub stamp: Option<String>,
    /// kubectl command, e.g. "k3s kubectl".
    #[serde(default = "default_kubectl")]
    pub kubectl: String,
    #[serde(rename = "bucket")]
    pub buckets: Vec<Bucket>,
    /// Buckets derived from what exists in `data_dir` (the backup job of the main S3 creates `cold-<bucket>` datasets at run time).
    #[serde(rename = "bucket_set", default)]
    pub sets: Vec<BucketSet>,
    /// Buckets expected because a SOURCE has them (the main S3 that the nightly backup copies): `<name_prefix><source bucket>`.
    pub source: Option<Source>,
}

#[derive(Deserialize, Clone)]
pub struct Source {
    /// host:port of an S3 endpoint of the source cluster (https).
    pub endpoint: String,
    /// sops file (binary) holding RCLONE_CONFIG_COLD_ACCESS_KEY_ID / _SECRET_ACCESS_KEY, the read-only identity of the backup job.
    pub sops_file: String,
    pub age_key_file: String,
    /// The backup dataset of a source bucket B is `<name_prefix>B`.
    pub name_prefix: String,
    #[serde(default)]
    pub dataset: bool,
    /// Backup names (with the prefix) that are retired and must not be expected.
    #[serde(default)]
    pub exclude: Vec<String>,
    /// A source bucket younger than this many hours is PENDING: the nightly backup creates its `<name_prefix>B` dataset on the first night
    /// after the bucket appeared, so until then the missing bucket is a note, not a failure (a release that activates in that window would
    /// otherwise be rejected by the receiver, OPS-QUEUE O119). It must exceed the interval of the nightly plus its longest run.
    #[serde(default = "default_pending_hours")]
    pub pending_hours: u64,
}

fn default_pending_hours() -> u64 {
    36
}

/// The two keys of the backup job's environment file (`NAME=value` lines, optionally `export`-ed and quoted).
pub fn parse_env_keys(text: &str) -> Option<(String, Secret)> {
    let mut access = None;
    let mut secret = None;
    for line in text.lines() {
        let line = line.trim().trim_start_matches("export ").trim();
        if let Some((k, v)) = line.split_once('=') {
            let v = v.trim().trim_matches('"').trim_matches('\'').to_owned();
            match k.trim() {
                "RCLONE_CONFIG_COLD_ACCESS_KEY_ID" => access = Some(v),
                "RCLONE_CONFIG_COLD_SECRET_ACCESS_KEY" => secret = Some(v),
                _ => {}
            }
        }
    }
    Some((access?, Secret::new(secret?.into_bytes())))
}

/// The backup buckets a source implies. `source_buckets` maps each bucket to its creation time (unix seconds; `None` when the gateway did
/// not give one that could be read, which counts as not pending: unknown is never excused). A bucket created less than `pending_hours`
/// before `now` is pending.
pub fn expand_source(source_buckets: &BTreeMap<String, Option<u64>>, src: &Source, explicit: &[Bucket], now: u64) -> Vec<Bucket> {
    source_buckets
        .iter()
        .map(|(b, created)| (format!("{}{b}", src.name_prefix), created))
        .filter(|(n, _)| !src.exclude.contains(n) && !explicit.iter().any(|e| &e.name == n))
        .map(|(name, created)| Bucket {
            name,
            secret: None,
            dataset: src.dataset,
            pending: created.is_some_and(|c| now.saturating_sub(c) < src.pending_hours.saturating_mul(3_600)),
        })
        .collect()
}

fn list_source(src: &Source) -> Result<BTreeMap<String, Option<u64>>, String> {
    let out = Command::new("sops")
        .args(["-d", "--input-type", "binary", "--output-type", "binary", &src.sops_file])
        .env("SOPS_AGE_KEY_FILE", &src.age_key_file)
        .output()
        .map_err(|e| format!("cannot run sops: {e}"))?;
    if !out.status.success() {
        return Err("sops could not unseal the read-only identity of the backup job".to_owned());
    }
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let (access, secret) = parse_env_keys(&text).ok_or("the identity file lacks its two keys")?;
    // The source cluster's gateways use the box CA, which is not in the system store; the request is authenticated by the SigV4
    // signature (same single exception as s3.rs, which does the gate's calls).
    let tls = ureq::tls::TlsConfig::builder().disable_verification(true).build();
    let config = ureq::Agent::config_builder()
        .tls_config(tls)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(30)))
        .build();
    let client = Client { agent: ureq::Agent::new_with_config(config), host: src.endpoint.clone(), scheme: "https" };
    let (status, body) = client.call("GET", "/", &access, &secret)?;
    if status != 200 {
        return Err(format!("the source ListBuckets answered HTTP {status}"));
    }
    Ok(parse_bucket_ages(&body))
}

#[derive(Deserialize, Clone)]
pub struct BucketSet {
    /// Every directory of `data_dir` whose name starts with this.
    pub prefix: String,
    #[serde(default)]
    pub dataset: bool,
    /// Retired names that must not be checked.
    #[serde(default)]
    pub exclude: Vec<String>,
}

/// The buckets a set stands for, from the directory names found in the data dir (pure, so the tests pin it).
pub fn expand_sets(dir_names: &[String], sets: &[BucketSet], explicit: &[Bucket]) -> Vec<Bucket> {
    let mut out = Vec::new();
    for set in sets {
        for n in dir_names {
            if n.starts_with(&set.prefix)
                && !set.exclude.contains(n)
                && !explicit.iter().any(|b| &b.name == n)
                && !out.iter().any(|b: &Bucket| &b.name == n)
            {
                out.push(Bucket { name: n.clone(), secret: None, dataset: set.dataset, pending: false });
            }
        }
    }
    out
}

fn default_kubectl() -> String {
    "kubectl".to_owned()
}

#[derive(Deserialize, Clone, Debug)]
pub struct Bucket {
    pub name: String,
    /// Secret holding the bucket owner's `access_key` / `secret_key`; absent = existence check only.
    pub secret: Option<String>,
    /// The bucket must be a ZFS dataset of its own (a mount below `data_dir`).
    #[serde(default)]
    pub dataset: bool,
    /// Younger than its first nightly backup (see `Source::pending_hours`): absent from the listing AND from the data dir is excused.
    #[serde(default)]
    pub pending: bool,
}

/// Names inside `<Name>..</Name>` of a ListBuckets answer (no XML crate for one flat tag).
pub fn parse_bucket_names(xml: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut rest = xml;
    while let Some(i) = rest.find("<Name>") {
        let after = &rest[i + 6..];
        match after.find("</Name>") {
            Some(j) => {
                out.insert(after[..j].to_owned());
                rest = &after[j + 7..];
            }
            None => break,
        }
    }
    out
}

/// Bucket name -> creation time (unix seconds) of a ListBuckets answer; the time is `None` when the answer has none or it cannot be read.
pub fn parse_bucket_ages(xml: &str) -> BTreeMap<String, Option<u64>> {
    fn tag(block: &str, name: &str) -> Option<String> {
        let open = format!("<{name}>");
        let from = block.find(&open)? + open.len();
        let to = block[from..].find(&format!("</{name}>"))?;
        Some(block[from..from + to].to_owned())
    }
    let mut out = BTreeMap::new();
    let mut rest = xml;
    while let Some(i) = rest.find("<Bucket>") {
        let after = &rest[i + "<Bucket>".len()..];
        let end = after.find("</Bucket>").unwrap_or(after.len());
        if let Some(name) = tag(&after[..end], "Name") {
            out.insert(name, tag(&after[..end], "CreationDate").and_then(|d| unix_from_rfc3339(&d)));
        }
        rest = &after[end..];
    }
    out
}

/// What was observed, fed to the pure judge.
pub struct Observed {
    /// The root ListBuckets succeeded (when it did not, that is THE problem and the per-bucket "not listed" lines would only bury it).
    pub root_ok: bool,
    pub listed: BTreeSet<String>,
    /// bucket -> HeadBucket status with its own identity
    pub head: BTreeMap<String, u16>,
    /// bucket -> Some(true) = own mount, Some(false) = plain directory, None = directory missing
    pub own_mount: BTreeMap<String, Option<bool>>,
}

/// A pending bucket (see `Bucket::pending`) that does not exist yet anywhere: neither listed by the gateway nor present in the data dir.
/// One that exists in only one of the two is a real inconsistency and is judged like any other.
fn is_pending_absent(b: &Bucket, seen: &Observed) -> bool {
    b.pending && !seen.listed.contains(&b.name) && matches!(seen.own_mount.get(&b.name), None | Some(None))
}

/// Every problem, one line each; empty = healthy. Pure, so the tests pin it.
pub fn judge(buckets: &[Bucket], seen: &Observed) -> Vec<String> {
    let mut problems = Vec::new();
    // A check that verified nothing proves nothing: an empty list must never refresh the stamp.
    if buckets.is_empty() {
        problems.push("nothing to verify: no bucket is declared or derived".to_owned());
    }
    for b in buckets {
        if is_pending_absent(b, seen) {
            continue;
        }
        if seen.root_ok && !seen.listed.contains(&b.name) {
            problems.push(format!("bucket {} is not in the root ListBuckets", b.name));
        }
        if b.secret.is_some() {
            match seen.head.get(&b.name) {
                Some(200) => {}
                Some(code) => problems.push(format!("bucket {}: its own identity gets HTTP {code}", b.name)),
                None => problems.push(format!("bucket {}: its own identity was not checked", b.name)),
            }
        }
        if b.dataset {
            match seen.own_mount.get(&b.name) {
                Some(Some(true)) => {}
                Some(Some(false)) => problems.push(format!(
                    "bucket {} is a plain directory on the parent dataset, not a dataset of its own (no own snapshots or backups)",
                    b.name
                )),
                _ => problems.push(format!("bucket {}: directory missing in the data dir", b.name)),
            }
        }
    }
    problems
}

fn kubectl(cfg: &Config, args: &[&str]) -> Result<String, String> {
    let mut parts = cfg.kubectl.split_whitespace();
    let prog = parts.next().ok_or("empty kubectl command")?;
    let out = Command::new(prog)
        .args(parts)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run {prog}: {e}"))?;
    if !out.status.success() {
        // stderr of kubectl names objects, never values
        return Err(format!("kubectl {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn secret_pair(cfg: &Config, ns: &str, name: &str) -> Result<(String, Secret), String> {
    let tpl = |key: &str| format!("{{{{index .data \"{key}\" | base64decode}}}}");
    let get = |key: &str| kubectl(cfg, &["-n", ns, "get", "secret", name, "-o", &format!("go-template={}", tpl(key))]);
    let access = get("access_key")?;
    let secret = get("secret_key")?;
    Ok((access, Secret::new(secret.into_bytes())))
}

struct Client {
    agent: ureq::Agent,
    host: String,
    scheme: &'static str,
}

impl Client {
    fn call(&self, method: &str, path: &str, access: &str, secret: &Secret) -> Result<(u16, String), String> {
        let (amz, day) = now_stamps();
        let sig = sign(access.as_bytes(), secret, method, &self.host, path, b"", &amz, &day);
        let url = format!("{}://{}{path}", self.scheme, self.host);
        let req = match method {
            "GET" => self.agent.get(&url),
            _ => return self.head(&url, &sig),
        };
        let mut res = req
            .header("x-amz-date", sig.amz_date.clone())
            .header("x-amz-content-sha256", sig.payload_hash.clone())
            .header("Authorization", sig.authorization.clone())
            .call()
            .map_err(|e| format!("{method} {path}: {e}"))?;
        let status = res.status().as_u16();
        let body = res.body_mut().read_to_string().unwrap_or_default();
        Ok((status, body))
    }

    fn head(&self, url: &str, sig: &crate::sig::SigHeaders) -> Result<(u16, String), String> {
        let res = self
            .agent
            .head(url)
            .header("x-amz-date", sig.amz_date.clone())
            .header("x-amz-content-sha256", sig.payload_hash.clone())
            .header("Authorization", sig.authorization.clone())
            .call()
            .map_err(|e| format!("HEAD {url}: {e}"))?;
        Ok((res.status().as_u16(), String::new()))
    }
}

/// The buckets of the configured sets, read from the data dir; an unreadable dir is an error, never an empty expansion.
pub fn derive_sets(data_dir: &str, sets: &[BucketSet], explicit: &[Bucket]) -> Result<Vec<Bucket>, String> {
    if sets.is_empty() {
        return Ok(Vec::new());
    }
    let rd = std::fs::read_dir(data_dir).map_err(|e| format!("data_dir {data_dir} is unreadable ({e}); the bucket sets cannot be derived"))?;
    let names: Vec<String> =
        rd.filter_map(|e| e.ok()).filter(|e| e.path().is_dir()).filter_map(|e| e.file_name().into_string().ok()).collect();
    Ok(expand_sets(&names, sets, explicit))
}

/// Temp file + rename, so a watcher never reads an empty or half-written stamp.
fn write_stamp(path: &str, epoch: u64) -> std::io::Result<()> {
    let tmp = format!("{path}.tmp");
    std::fs::write(&tmp, format!("{epoch}\n"))?;
    std::fs::rename(&tmp, path)
}

fn own_mount(data_dir: &Path, bucket: &str) -> Option<bool> {
    let parent = std::fs::metadata(data_dir).ok()?.dev();
    let dir = std::fs::metadata(data_dir.join(bucket)).ok()?;
    Some(dir.dev() != parent)
}

/// Runs the whole verification; returns the exit code (0 healthy).
pub fn run(cfg: &Config, out: &mut dyn FnMut(&str)) -> i32 {
    let (ns, svc) = match cfg.service.split_once('/') {
        Some(p) => p,
        None => {
            out("service must be namespace/name");
            return 2;
        }
    };
    let endpoint = (|| -> Result<String, String> {
        let ip = kubectl(cfg, &["-n", ns, "get", "svc", svc, "-o", "jsonpath={.spec.clusterIP}"])?;
        let port = kubectl(cfg, &["-n", ns, "get", "svc", svc, "-o", "jsonpath={.spec.ports[0].port}"])?;
        Ok(format!("{}:{}", ip.trim(), port.trim()))
    })();
    let host = match endpoint {
        Ok(h) => h,
        Err(e) => {
            out(&format!("FAIL cannot find the gateway: {e}"));
            return 1;
        }
    };
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(20)))
        .build();
    let client = Client { agent: ureq::Agent::new_with_config(config), host, scheme: "http" };

    let mut all: Vec<Bucket> = cfg.buckets.clone();
    let mut problems: Vec<String> = Vec::new();
    match derive_sets(&cfg.data_dir, &cfg.sets, &cfg.buckets) {
        Ok(more) => all.extend(more),
        Err(e) => problems.push(e),
    }
    if let Some(src) = &cfg.source {
        match list_source(src) {
            Ok(names) if names.is_empty() => {
                problems.push("the source cluster lists no bucket at all; that is not a healthy state for this check".to_owned())
            }
            Ok(names) => {
                let more = expand_source(&names, src, &all, crate::time_util::now_secs() as u64);
                all.extend(more);
            }
            Err(e) => problems.push(format!("the source bucket list could not be read: {e}")),
        }
    }
    let mut seen = Observed { root_ok: false, listed: BTreeSet::new(), head: BTreeMap::new(), own_mount: BTreeMap::new() };

    match secret_pair(cfg, ns, &cfg.root_secret).and_then(|(a, s)| client.call("GET", "/", &a, &s)) {
        Ok((200, body)) => {
            seen.root_ok = true;
            seen.listed = parse_bucket_names(&body);
        }
        Ok((code, _)) => problems.push(format!("root ListBuckets answered HTTP {code}")),
        Err(e) => problems.push(format!("root ListBuckets failed: {e}")),
    }
    for b in &all {
        if let Some(sec) = &b.secret {
            match secret_pair(cfg, ns, sec).and_then(|(a, s)| client.call("HEAD", &format!("/{}", b.name), &a, &s)) {
                Ok((code, _)) => {
                    seen.head.insert(b.name.clone(), code);
                }
                Err(e) => problems.push(format!("bucket {}: {e}", b.name)),
            }
        }
        if b.dataset {
            seen.own_mount.insert(b.name.clone(), own_mount(Path::new(&cfg.data_dir), &b.name));
        }
    }
    problems.extend(judge(&all, &seen));
    let pending: Vec<&str> = all.iter().filter(|b| is_pending_absent(b, &seen)).map(|b| b.name.as_str()).collect();
    if !pending.is_empty() {
        out(&format!("note: pending, their source bucket is younger than its first nightly backup: {}", pending.join(", ")));
    }

    let declared: BTreeSet<&str> = all.iter().map(|b| b.name.as_str()).collect();
    let extra: Vec<&String> = seen.listed.iter().filter(|n| !declared.contains(n.as_str())).collect();
    if !extra.is_empty() {
        out(&format!("note: buckets live but not declared: {}", extra.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
    }
    if problems.is_empty() {
        if let Some(stamp) = &cfg.stamp
            && let Err(e) = write_stamp(stamp, crate::time_util::now_secs() as u64)
        {
            out(&format!("FAIL cannot write the stamp {stamp}: {e}"));
            return 1;
        }
        out(&format!(
            "ok: {} buckets verified ({} declared, {} derived, {} pending)",
            all.len() - pending.len(),
            cfg.buckets.len(),
            all.len() - cfg.buckets.len() - pending.len(),
            pending.len()
        ));
        0
    } else {
        for p in &problems {
            out(&format!("FAIL {p}"));
        }
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(name: &str, secret: bool, dataset: bool) -> Bucket {
        Bucket { name: name.into(), secret: secret.then(|| "s".to_owned()), dataset, pending: false }
    }

    #[test]
    fn sets_expand_by_prefix_minus_excluded_and_explicit() {
        let names: Vec<String> = ["cold-a", "cold-retired", "hot", "cold-b", "cnpg-shared"].iter().map(|s| s.to_string()).collect();
        let sets = vec![BucketSet { prefix: "cold-".into(), dataset: true, exclude: vec!["cold-retired".into()] }];
        let explicit = vec![b("cold-b", true, false)];
        let got: Vec<String> = expand_sets(&names, &sets, &explicit).into_iter().map(|x| x.name).collect();
        assert_eq!(got, vec!["cold-a".to_owned()]);
        assert!(expand_sets(&names, &[], &explicit).is_empty());
    }

    #[test]
    fn env_keys_parse_plain_exported_and_quoted() {
        let t = "# c\nexport RCLONE_CONFIG_COLD_ACCESS_KEY_ID='AK'\nRCLONE_CONFIG_COLD_SECRET_ACCESS_KEY=\"SK\"\nOTHER=1\n";
        let (a, s) = parse_env_keys(t).unwrap();
        assert_eq!(a, "AK");
        assert_eq!(s.expose(), b"SK");
        assert!(parse_env_keys("RCLONE_CONFIG_COLD_ACCESS_KEY_ID=x\n").is_none());
    }

    fn source(pending_hours: u64) -> Source {
        Source {
            endpoint: "h:1".into(),
            sops_file: "f".into(),
            age_key_file: "k".into(),
            name_prefix: "cold-".into(),
            dataset: true,
            exclude: vec!["cold-gone".into()],
            pending_hours,
        }
    }

    #[test]
    fn source_buckets_map_to_backup_names_minus_excluded() {
        let names = BTreeMap::from([("a".to_owned(), None), ("gone".to_owned(), None), ("b".to_owned(), None)]);
        let got: Vec<String> = expand_source(&names, &source(36), &[b("cold-b", false, false)], 1_000_000).into_iter().map(|x| x.name).collect();
        assert_eq!(got, vec!["cold-a".to_owned()]);
    }

    #[test]
    fn a_young_source_bucket_is_pending_an_old_or_undated_one_is_not() {
        let now = 10 * 86_400;
        let names = BTreeMap::from([
            ("young".to_owned(), Some(now - 35 * 3_600)),
            ("edge".to_owned(), Some(now - 36 * 3_600)),
            ("old".to_owned(), Some(now - 3 * 86_400)),
            ("undated".to_owned(), None),
            ("future".to_owned(), Some(now + 600)),
        ]);
        let got: BTreeMap<String, bool> = expand_source(&names, &source(36), &[], now).into_iter().map(|x| (x.name, x.pending)).collect();
        assert_eq!(
            got,
            BTreeMap::from([
                ("cold-young".to_owned(), true),
                ("cold-edge".to_owned(), false),
                ("cold-old".to_owned(), false),
                ("cold-undated".to_owned(), false),
                ("cold-future".to_owned(), true),
            ])
        );
    }

    #[test]
    fn ages_come_from_the_listing() {
        let xml = "<ListAllMyBucketsResult><Owner><ID>x</ID></Owner><Buckets>\
            <Bucket><Name>a</Name><CreationDate>2026-10-27T12:00:00Z</CreationDate></Bucket>\
            <Bucket><Name>b</Name></Bucket>\
            <Bucket><Name>c</Name><CreationDate>garbage</CreationDate></Bucket></Buckets></ListAllMyBucketsResult>";
        assert_eq!(
            parse_bucket_ages(xml),
            BTreeMap::from([("a".to_owned(), Some(1_793_102_400)), ("b".to_owned(), None), ("c".to_owned(), None)])
        );
        assert!(parse_bucket_ages("<x/>").is_empty());
    }

    #[test]
    fn parses_names() {
        let xml = "<ListAllMyBucketsResult><Buckets><Bucket><Name>a</Name></Bucket><Bucket><Name>b-c</Name></Bucket></Buckets></ListAllMyBucketsResult>";
        assert_eq!(parse_bucket_names(xml), BTreeSet::from(["a".to_owned(), "b-c".to_owned()]));
        assert!(parse_bucket_names("<x/>").is_empty());
    }

    fn healthy() -> Observed {
        Observed {
            root_ok: true,
            listed: BTreeSet::from(["a".into(), "extra".into()]),
            head: BTreeMap::from([("a".into(), 200)]),
            own_mount: BTreeMap::from([("a".into(), Some(true))]),
        }
    }

    #[test]
    fn healthy_has_no_problems() {
        assert!(judge(&[b("a", true, true)], &healthy()).is_empty());
    }

    #[test]
    fn an_empty_check_is_a_problem_not_a_pass() {
        let p = judge(&[], &healthy());
        assert_eq!(p.len(), 1);
        assert!(p[0].contains("nothing to verify"));
    }

    #[test]
    fn a_failed_root_listing_is_not_repeated_per_bucket() {
        let mut o = healthy();
        o.root_ok = false;
        o.listed.clear();
        assert!(judge(&[b("a", true, true)], &o).is_empty(), "the root failure is reported once, by run()");
    }

    #[test]
    fn an_unreadable_data_dir_fails_when_sets_are_configured() {
        let sets = vec![BucketSet { prefix: "cold-".into(), dataset: true, exclude: vec![] }];
        assert!(derive_sets("/nonexistent/verify-s3-test", &sets, &[]).unwrap_err().contains("unreadable"));
        assert!(derive_sets("/nonexistent/verify-s3-test", &[], &[]).unwrap().is_empty());
    }

    #[test]
    fn stamp_is_written_atomically() {
        let dir = std::env::temp_dir().join(format!("verify-s3-stamp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("stamp");
        write_stamp(p.to_str().unwrap(), 42).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "42\n");
        assert!(!dir.join("stamp.tmp").exists());
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn missing_from_listing_is_a_problem() {
        let p = judge(&[b("gone", false, false)], &healthy());
        assert_eq!(p.len(), 1);
        assert!(p[0].contains("not in the root ListBuckets"));
    }

    #[test]
    fn wrong_identity_status_is_a_problem() {
        let mut o = healthy();
        o.head.insert("a".into(), 403);
        assert!(judge(&[b("a", true, true)], &o)[0].contains("HTTP 403"));
    }

    #[test]
    fn plain_directory_is_a_problem() {
        let mut o = healthy();
        o.own_mount.insert("a".into(), Some(false));
        assert!(judge(&[b("a", true, true)], &o)[0].contains("plain directory"));
    }

    #[test]
    fn missing_directory_is_a_problem() {
        let mut o = healthy();
        o.own_mount.insert("a".into(), None);
        assert!(judge(&[b("a", true, true)], &o)[0].contains("directory missing"));
    }

    #[test]
    fn a_bucket_without_dataset_flag_may_be_a_plain_directory() {
        let mut o = healthy();
        o.own_mount.insert("a".into(), Some(false));
        assert!(judge(&[b("a", true, false)], &o).is_empty());
    }

    fn pending(name: &str) -> Bucket {
        Bucket { pending: true, ..b(name, false, true) }
    }

    #[test]
    fn a_pending_bucket_that_exists_nowhere_is_excused() {
        let mut o = healthy();
        o.own_mount.insert("cold-new".into(), None);
        assert!(judge(&[b("a", true, true), pending("cold-new")], &o).is_empty());
        // not even probed (never inserted) is the same absence
        assert!(judge(&[pending("cold-new")], &healthy()).is_empty());
        assert!(is_pending_absent(&pending("cold-new"), &o));
    }

    #[test]
    fn a_pending_bucket_that_exists_is_judged_like_any_other() {
        // listed but its directory is missing: inconsistent
        let mut o = healthy();
        o.listed.insert("cold-new".into());
        o.own_mount.insert("cold-new".into(), None);
        assert!(judge(&[pending("cold-new")], &o)[0].contains("directory missing"));
        // present as a directory but not listed
        let mut o = healthy();
        o.own_mount.insert("cold-new".into(), Some(true));
        assert!(judge(&[pending("cold-new")], &o)[0].contains("not in the root ListBuckets"));
        // a plain directory instead of a dataset
        let mut o = healthy();
        o.listed.insert("cold-new".into());
        o.own_mount.insert("cold-new".into(), Some(false));
        assert!(judge(&[pending("cold-new")], &o)[0].contains("plain directory"));
    }

    #[test]
    fn a_missing_bucket_that_is_not_pending_is_still_a_problem() {
        let mut o = healthy();
        o.own_mount.insert("cold-old".into(), None);
        let p = judge(&[b("cold-old", false, true)], &o);
        assert_eq!(p.len(), 2, "{p:?}");
    }
}
