<!-- SPDX-License-Identifier: LGPL-3.0-or-later -->
# corbet.cswd - SeaweedFS on rented Pulsed Media seedboxes

<!-- ccid:security:begin (rendered by ccid render; do not edit by hand) -->
**Security and dependencies:** watched by Renovate (with OSV vulnerability alerts); an update is merged only when its tests pass. See the [security policy](SECURITY.md).
<!-- ccid:security:end -->

An Ansible collection that runs [SeaweedFS](https://github.com/seaweedfs/seaweedfs) on rented seedbox accounts (Pulsed Media
"Storage Box" class: shared Debian VMs, **no root**, one unprivileged user). Nothing runs as root, nothing needs `become`,
nothing is installed outside the account's home directory. The box basics (inventory, fact sheets, debloat, hardening, TLS
leaf) come from the sibling collection [cpmd](https://git.corbet.ch/corbet-infra/cpmd), which this collection depends on
(`corbet.cpmd >= 0.1.0` in `galaxy.yml`).

## What it does

The `seaweedfs_volume` role installs a pinned, checksummed `weed` release and manages four SeaweedFS services as
`systemd --user` units with mutual TLS: a volume server on every box, and optionally a master (Raft), a filer with a local
leveldb2 store and an S3 gateway on the same box. It also ships optional box-local helpers:

- `swfs-filerwatch` - a filer cut off from most of its peers stops itself and its S3 gateway, and starts them again after a
  majority has been reachable for a while (the filer lock ring has no filer-to-filer health check).
- `swfs-health` - a health JSON per box over HTTPS with a required client certificate, for a monitoring system to poll.
- `swfs-maint` - a weekly, box-local EC scrub and cleanup run from a systemd user timer.
- `swfs-master-guard` - restarts this box's master when it is `active` for systemd but silent on `/cluster/status`.
- `pmd_account` role / `swfs-docker-guard` - keeps the provider's rootless Docker from running in the account.

Volumes are packed files: a box holds a few hundred files however many objects it stores. That matters because the provider
counts every file against a file quota (soft limit 500 files per GiB of disk), which is the limit that bites first with
small objects. Replication `010` keeps two copies on different racks (one rack per box).

## Requirements

- Debian bookworm, x86_64 (the role downloads the `linux_amd64` release), `systemd --user`.
- Ansible >= 2.16 (`meta/runtime.yml`, `galaxy_info.min_ansible_version`).
- The sibling collection `corbet.cpmd` for inventory basics, the TLS leaf (`corbet.cpmd.tls`) and sops lookups
  (`corbet.cpmd.sops`).

## Roles

### `seaweedfs_volume`

Installs and configures `weed volume` on one box; starting is a separate switch (`seaweedfs_volume_start`). The optional
master, filer and S3 gateway run on the same box when enabled. Playbook: `corbet.cswd.seaweedfs_volume`.

Required settings are asserted by the role: `seaweed_master`, `seaweed_http_port > 0`, `seaweed_grpc_port > 0`,
`seaweed_ca_cert_file` and `seaweed_ca_key_sops_file`; when `seaweed_master_enable` is true, both master ports must be set too.

#### Install, paths and TLS

| Variable | Default | Purpose |
|---|---|---|
| `seaweed_version` | `"4.51"` | SeaweedFS release to install; also the name of the binary directory. |
| `seaweed_download_url` | `https://github.com/seaweedfs/seaweedfs/releases/download/{{ seaweed_version }}/linux_amd64.tar.gz` | Release archive. |
| `seaweed_sha256` | `c03be37416a8ee672c77766e20b22a4e1430744c3af2668599a4b6eeaec14cee` | SHA-256 checked by `get_url`. |
| `seaweed_base_dir` | `{{ ansible_facts['user_dir'] }}/cold` | Account directory for binaries, data, logs and TLS. |
| `seaweed_bin_dir` | `{{ seaweed_base_dir }}/bin` | Binary root; the release is unpacked below it. |
| `seaweed_data_dir` | `{{ seaweed_base_dir }}/data/seaweed` | Volume server data directory. |
| `seaweed_log_dir` | `{{ seaweed_base_dir }}/log` | Unit log directory. |
| `seaweed_tls_dir` | `{{ seaweed_base_dir }}/tls` | `key.pem`, `cert.pem`, `ca.pem`. |
| `seaweed_tls_names` | `["{{ cpmd_label \| default(inventory_hostname) }}", localhost]` | DNS names of the leaf certificate. |
| `seaweed_tls_ips` | `["{{ ansible_host }}", "127.0.0.1"]` | IP addresses of the leaf certificate. |
| `seaweed_ca_cert_file` | `""` | CA certificate path on the controller; required. |
| `seaweed_ca_key_sops_file` | `""` | sops file holding the CA key; required. |
| `seaweed_ca_key_sops_key` | `ca_key` | Key inside the CA sops file. |
| `seaweed_leaf_days` | `825` | Lifetime of the issued leaf certificate. |
| `seaweedfs_volume_start` | `false` | Start (and restart on change) the enabled units. |

#### Volume server and cluster addressing

| Variable | Default | Purpose |
|---|---|---|
| `seaweed_http_port` | `0` | HTTPS port of the volume server; a provider-assigned port. |
| `seaweed_grpc_port` | `0` | gRPC port of the volume server; an unused assigned port. |
| `seaweed_public_ip` | `{{ ansible_host }}` | Address used in unit arguments and certificates. |
| `seaweed_master` | `""` | `host:httpPort` of the master(s), comma-separated. |
| `seaweed_data_center` | `dc1` | Data center passed to volume, filer and S3 units. |
| `seaweed_rack` | `{{ inventory_hostname }}` | One rack per box, so replication `010` spreads copies. |
| `seaweed_max_volumes` | `40` | `-max` volume limit of the volume server. |
| `seaweed_min_free_space` | `5GiB` | `-minFreeSpace` of the volume server. |
| `seaweed_index` | `memory` | Volume index type (one `.idx` file per volume). |
| `seaweed_compaction_mbps` | `10` | Compaction rate limit. |
| `seaweed_idle_timeout` | `60` | Idle timeout of the volume server. |
| `seaweed_volume_size_limit_mb` | `1024` | Master `-volumeSizeLimitMB`. |
| `seaweed_default_replication` | `"010"` | Master `-defaultReplication`, two copies on different racks. |
| `seaweed_volume_upload_limit_mb` | `0` | In-flight upload budget; `0` keeps the weed default. |
| `seaweed_volume_download_limit_mb` | `0` | In-flight download budget; `0` keeps the weed default. |

#### Optional master

| Variable | Default | Purpose |
|---|---|---|
| `seaweed_master_enable` | `false` | Run `weed master` on this box. |
| `seaweed_master_http_port` | `0` | Master HTTP port. |
| `seaweed_master_grpc_port` | `0` | Master gRPC port. |
| `seaweed_master_peers` | `""` | `-peers` list; empty means a single master. |
| `seaweed_master_election_timeout` | `""` | `-electionTimeout`; empty keeps the weed default. |
| `seaweed_inventory_group` | `swfs` | Group whose members are added to the master admin white list. |
| `seaweed_master_whitelist` | members of `seaweed_inventory_group` plus `127.0.0.1`, comma-joined | `-whiteList` for the master HTTP admin handlers. |
| `seaweed_master_sleep_minutes` | `17` | `[master.maintenance] sleep_minutes`. |
| `seaweed_master_scripts` | lock; `volume.fix.replication -apply -doDelete=false`; `s3.clean.uploads -timeAgo=24h`; unlock | `[master.maintenance] scripts` in `master.toml`. |
| `seaweed_jwt_sops_file` | `""` | sops file with the volume-write JWT signing key; empty disables JWT. |
| `seaweed_jwt_sops_key` | `jwt_signing_key` | Key inside the JWT sops file. |

The master unit also sets `-garbageThreshold=0.3` and `-volumePreallocate=false`; `master.toml` sets the maintenance scripts,
`sleep_minutes` and the volume growth copy counts (`2/2/1/1`).

#### Optional filer and S3 gateway

| Variable | Default | Purpose |
|---|---|---|
| `seaweed_filer_enable` | `false` | Run the filer and the S3 gateway on this box. |
| `seaweed_filer_http_port` | `0` | Filer HTTP port. |
| `seaweed_filer_grpc_port` | `0` | Filer gRPC port. |
| `seaweed_s3_https_port` | `0` | S3 HTTPS port. |
| `seaweed_s3_grpc_port` | `0` | S3 gRPC port. |
| `seaweed_s3_sops_file` | `""` | sops file with the S3 admin identity. |
| `seaweed_s3_access_sops_key` | `""` | Access-key name inside that sops file. |
| `seaweed_s3_secret_sops_key` | `""` | Secret-key name inside that sops file. |
| `seaweed_s3_backup_sops_file` | `""` | Optional second identity, `backup`, with Read and List only. |
| `seaweed_s3_backup_access_sops_key` | `access_key` | Access-key name for the backup identity. |
| `seaweed_s3_backup_secret_sops_key` | `secret_key` | Secret-key name for the backup identity. |
| `seaweed_s3_app_identities` | `[]` | Per-bucket application identities; see the item fields below. |
| `seaweed_s3_bucket_owner` | `jfs` | Owner of the buckets created by the role. |
| `seaweed_s3_cache_mb` | `0` | S3 `-cacheCapacityMB`. |
| `seaweed_s3_reader_cache_mb` | `8` | S3 `-readerCacheSizeMB`. |
| `seaweed_s3_upload_limit_mb` | `32` | S3 `-concurrentUploadLimitMB`. |
| `seaweed_s3_upload_files` | `2` | S3 `-concurrentFileUploadLimit`. |
| `seaweed_s3_metrics_port` | `19327` | Prometheus port of the S3 gateway, bound to loopback. |
| `seaweed_filer_block_cache_mb` | `4` | leveldb2 `block_cache_size_mb`. |
| `seaweed_filer_write_buffer_mb` | `4` | leveldb2 `write_buffer_size_mb`. |

Each item of `seaweed_s3_app_identities` has the fields `name`, `bucket`, `sops_file`, `access_sops_key` and
`secret_sops_key`; the identity gets `Read:<bucket>`, `Write:<bucket>` and `List:<bucket>`. The role creates missing
application buckets once per cluster through `weed shell` when `seaweed_filer_enable`, `seaweedfs_volume_start` and a
non-empty identity list are set.

#### Memory limits and OOM order

| Variable | Default | Purpose |
|---|---|---|
| `seaweed_gomemlimit_master` | `120MiB` | `GOMEMLIMIT` of the master unit. |
| `seaweed_gomemlimit_volume` | `250MiB` | `GOMEMLIMIT` of the volume unit. |
| `seaweed_gomemlimit_filer` | `300MiB` | `GOMEMLIMIT` of the filer unit. |
| `seaweed_gomemlimit_s3` | `250MiB` | `GOMEMLIMIT` of the S3 unit. |
| `seaweed_oom_master` | `0` | `OOMScoreAdjust` of the master unit (killed last). |
| `seaweed_oom_volume` | `300` | `OOMScoreAdjust` of the volume unit. |
| `seaweed_oom_filer` | `600` | `OOMScoreAdjust` of the filer unit. |
| `seaweed_oom_s3` | `900` | `OOMScoreAdjust` of the S3 unit (killed first). |
| `seaweed_limitdata_master` | `""` | `LimitDATA` of the master unit; empty means no limit. |
| `seaweed_limitdata_volume` | `""` | `LimitDATA` of the volume unit. |
| `seaweed_limitdata_filer` | `""` | `LimitDATA` of the filer unit. |
| `seaweed_limitdata_s3` | `""` | `LimitDATA` of the S3 unit. |
| `seaweed_disable_thp` | `false` | Set `GODEBUG=disablethp=1` on the weed units. |
| `seaweed_filer_gctrace` | `false` | Set `GODEBUG=gctrace=1` on the filer unit. |
| `seaweed_unit_budgets_mib` | mapping below | Declared RAM budget per unit. |
| `seaweed_unit_budgets_file` | `{{ seaweed_base_dir }}/etc/unit-budgets.json` | Where the role writes that mapping for `swfs-health`. |

`seaweed_unit_budgets_mib` defaults to `weed-master: 70`, `weed-volume: 90`, `weed-filer: 280`, `weed-s3: 100`,
`weed-binary: 110`, `otelcol: 45`, `node_exporter: 32`, `swfs-health: 50`, `radar: 20`, `panel: 90`, `docker: 0`.

#### Helper switches: filerwatch, health, maintenance, master guard, cache

| Variable | Default | Purpose |
|---|---|---|
| `seaweed_filerwatch_enable` | `false` | Install `swfs-filerwatch` (needs the filer). |
| `seaweed_filerwatch_mode` | `observe` | `observe` logs decisions only; `enforce` stops and starts units. |
| `seaweed_filerwatch_interval` | `10` | Probe interval, seconds. |
| `seaweed_filerwatch_fence_seconds` | `60` | Time below a majority before fencing. |
| `seaweed_filerwatch_unfence_seconds` | `300` | Time with a majority before unfencing. |
| `seaweed_filerwatch_filers` | `""` | Comma-separated `host:grpcport` of all filers. |
| `seaweed_filerwatch_masters` | `""` | Comma-separated `host:grpcport` of the masters, logged only. |
| `seaweed_health_enable` | `false` | Install `swfs-health`. |
| `seaweed_health_port` | `0` | Port of `/health.json`. |
| `seaweed_health_cluster` | `false` | Also run the cluster-wide checks on this box. |
| `seaweed_health_peer_s3` | `""` | Comma-separated `https://host:port` of every filer's S3 gateway. |
| `seaweed_health_marker` | `true` | Write the marker object; `false` reports filer lag and write time as unknown. |
| `seaweed_maint_enable` | `false` | Install the `swfs-maint` service and timer. |
| `seaweed_maint_apply` | `false` | Run the maintenance for real; otherwise dry-run. |
| `seaweed_maint_index` | `-1` | Box index in the ring (`0..6`), also selects the night. |
| `seaweed_maint_boxes` | `7` | Number of boxes in the ring. |
| `seaweed_maint_threshold` | `0.3` | Deleted-share threshold for EC cleanup. |
| `seaweed_maint_masters` | `{{ seaweed_master }}` | Masters passed to `weed shell`. |
| `seaweed_maint_time` | `"02:00:00"` | Timer time of day. |
| `seaweed_master_guard_enable` | `false` | Install `swfs-master-guard` (needs the master). |
| `seaweed_master_guard_act` | `true` | `false` logs the decision and restarts nothing. |
| `seaweed_master_guard_down_s` | `180` | Silence before the guard may act. |
| `seaweed_master_guard_stagger_s` | `20` | Extra delay per index in the master list. |
| `seaweed_master_guard_cooldown_s` | `1800` | Minimum time between restarts. |
| `seaweed_master_guard_max_restarts` | `3` | Restart limit per 24 hours. |
| `seaweed_cache_trim_high_mib` | `0` | Charged MiB above which the cache governor trims; `0` disables it. |
| `seaweed_cache_trim_low_mib` | `850` | Charged MiB to trim down to. |
| `seaweed_cache_trim_min_age_s` | `600` | Minimum age of a file before its cache may be dropped. |
| `seaweed_cache_trim_ldb` | `false` | Also drop clean filer leveldb `.ldb` tables from the cache. |
| `seaweed_cache_trim_logs` | `true` | Also drop clean `*.log` files in `seaweed_log_dir` from the cache. |
| `seaweed_cache_trim_fast_above_mib` | `0` | Charged MiB above which the governor samples faster; `0` disables it. |
| `seaweed_cache_trim_fast_interval_s` | `5` | Fast sampling interval. |
| `seaweed_guard_high_mib` | `1150` | Charged MiB above which `swfs-health` stops non-core processes; `0` disables it. |
| `seaweed_degrade` | `true` | Let `swfs-health` stop and restart this box's volume server while it is stalled. |

The timer night is derived from `seaweed_maint_index`: index `0` is Tuesday 02:00, index `6` is Monday 02:00.

#### Docker guard, retirement lists and other switches

| Variable | Default | Purpose |
|---|---|---|
| `seaweed_docker_guard_enable` | `false` | Include `pmd_account` on this box (Docker guard). |
| `seaweed_docker_guard_act` | `false` | `true` stops the provider's Docker; `false` only logs. |
| `seaweed_docker_neutralize_daemon_json` | `false` | Replace `~/.config/docker/daemon.json` with invalid JSON so dockerd refuses to start. |
| `seaweed_pikkumies_off` | `true` | Keep the provider's Pikkumies process off (passed to `pmd_account`). |
| `seaweed_retired_files` | list of exact paths | Files removed with `state: absent`; each entry may carry a `dir` removed with `rmdir` when empty. |
| `seaweed_retired_units` | `swfs-ec-maint.timer`, `swfs-ec-maint.service`, `crfs-quota.timer`, `crfs-quota.service`, `rustfs.service` | User units stopped and disabled before their files are removed. |

### `pmd_account`

The account part shared by every Pulsed Media account: keeps the provider's rootless Docker from running. Used by
`playbooks/pmd_account.yml` and included by `seaweedfs_volume` when `seaweed_docker_guard_enable` is true.

| Variable | Default | Purpose |
|---|---|---|
| `pmd_base_dir` | `{{ ansible_facts['user_dir'] }}/pmd` | Account part base directory. |
| `pmd_bin_dir` | `{{ pmd_base_dir }}/bin` | Script directory. |
| `pmd_log_dir` | `{{ pmd_base_dir }}/log` | Log directory. |
| `pmd_docker_guard_enable` | `false` | Install and enable the Docker path/service units. |
| `pmd_docker_guard_act` | `false` | `true` stops the Docker tree; `false` only logs. |
| `pmd_docker_neutralize_daemon_json` | `false` | Make dockerd refuse to start by writing invalid JSON. |
| `pmd_pikkumies_off` | `false` | Remove Pikkumies crontab lines and stop its processes. |

## Playbooks

| Playbook | Hosts | Variables | Purpose |
|---|---|---|---|
| `corbet.cswd.seaweedfs_volume` | `target` (mandatory), `serial: service_serial \| default(1)` | `target`, `service_serial` | Apply the `seaweedfs_volume` role to one host or a group. |
| `corbet.cswd.pmd_account` | `target \| default('vcld')`, facts gathered | `target` | Apply `pmd_account` with the Docker guard and daemon.json neutralization enabled. |

### Observability agent on rented boxes (seed / vcld and the retired cld tier)

`playbooks/o11y_box_agent.yml` (`corbet.cswd.o11y_box_agent`, with its companion script and unit templates under
`playbooks/o11y-box-agent/`) is a separate playbook outside the roles. It installs the OpenTelemetry Collector
(`o11y-otelcol.service`) and `node_exporter` (`o11y-node-exporter.service`) as `systemd --user` units on a rented box
without touching any SeaweedFS role or unit.

- `seed` (group `vcld`) is the kept box and gets the `-noswfs` variant without SeaweedFS scrape jobs (no
  `seaweed_master_http_port` is required).
- The former production `cld` cold-storage tier on the other rented boxes is retired (MEGA supplanted it); this
  playbook and the SeaweedFS code stay intact as a living capability with no `cld` machines attached at present.
- Taking a new storage server in: add the box to the fleet inventory with its facts file (`ansible/facts/<box>.json`),
  collector variant (`catalog/collectors/cld.json`) and device relay token, then run the playbook with
  `-e target=<box> -e o11y_relay_sops_file=<path> -e otelcol_bin=<path> -e node_exporter_bin=<path>` (pass
  `-e agent_state=stopped` to stop and disable both units). The collector catalog defaults to
  `{{ inventory_dir }}/../../catalog/collectors/cld.json` (matching the fleet repo layout beside
  `ansible/facts/<box>.json`) and can be overridden with `-e o11y_collector_catalog=<path>` (passed to
  `gen-config.py --source`). `o11y_relay_sops_file` (inventory var or `-e`, required when `agent_state=started`)
  names the sops file holding `device_tokens[<box>]`. Standalone usage:
  `playbooks/o11y-box-agent/gen-config.py --source <cld.json> ...`. For a `vcld` box such as `seed` without SeaweedFS,
  run with `-e target=seed` and omit `seaweed_master_http_port`.

## Helper scripts

These are copied to the box by the roles and started by the generated units. All are Python 3 standard library only
except `swfs-maint.sh`, which is Bash.

### `swfs-health.py`

| Option | Default | Purpose |
|---|---|---|
| `--port` | required | HTTP(S) port. |
| `--interval` | `60` | Local sampling interval, seconds. |
| `--trim-dir` | - | Volume directory whose clean files may leave the page cache. |
| `--guard-high` | `0` | Charged MiB above which non-core processes are stopped; `0` is off. |
| `--degrade` | off | Stop the volume server while the host is stalled. |
| `--trim-high` | `0` | Charged MiB above which trimming starts. |
| `--trim-low` | `0` | Charged MiB to trim down to. |
| `--trim-log-dir` | - | Also trim `*.log` files in this directory. |
| `--trim-ldb-dir` | - | Also trim immutable `.ldb` tables in this directory. |
| `--trim-fast-above` | `0` | Charged MiB above which fast sampling is used. |
| `--trim-fast-interval` | `5.0` | Fast sampling interval. |
| `--trim-min-age` | `600` | Minimum file age before trimming. |
| `--volume-status` | - | HTTPS URL of this box's volume server `/status`. |
| `--volume-size-limit-mb` | `0` | Master volume size limit for the read-only rule. |
| `--budgets` | - | JSON `{unit: MiB}` budget file. |
| `--cluster` | off | Run the cluster-wide checks. |
| `--weed` | - | Path to the `weed` binary. |
| `--masters` | - | Master list. |
| `--s3-json` | `~/.seaweedfs/s3.json` | S3 identity file. |
| `--own-s3` | - | HTTPS URL of this box's S3 gateway. |
| `--peer-s3` | `""` | Comma-separated S3 gateway URLs of the peers. |
| `--bucket` | `health` | Marker bucket. |
| `--no-marker` | off | Do not write the marker object. |
| `--expected-nodes` | `0` | Data nodes the leader must see; `0` uses the peer count. |
| `--cacert` | - | CA bundle for HTTPS and client-certificate verification. |
| `--tls-cert` | - | Serve HTTPS and require a client certificate. |
| `--tls-key` | - | Key for `--tls-cert`. |

It serves `GET /health.json` (and `/`) and answers 404 for other paths.

### `swfs-filerwatch.py`

| Option | Default | Purpose |
|---|---|---|
| `--filers` | required | Comma-separated `host:grpcport` of all filers, this one included. |
| `--self` | required | `host:grpcport` of this box's filer. |
| `--masters` | `""` | Masters probed for the event log only. |
| `--interval` | `10` | Probe interval, seconds. |
| `--fence-seconds` | `60` | Time below a majority before fencing. |
| `--unfence-seconds` | `300` | Time with a majority before unfencing. |
| `--flap-window` | `1800` | Window in which a re-fence doubles the unfence wait. |
| `--max-unfence-seconds` | `3600` | Cap of the doubled unfence wait. |
| `--strikes` | `3` | Consecutive failed connects before a peer counts as unreachable. |
| `--observe` | off | Log `WOULD FENCE` / `WOULD UNFENCE`; touch no unit. |
| `--stop-cmd` | required | Command that stops the S3 gateway and filer. |
| `--start-cmd` | required | Command that starts them again. |
| `--flag-file` | required | Marker recording that this helper stopped the units. |
| `--status-file` | - | JSON status output path. |
| `--event-log` | - | Event log path. |

### `swfs-master-guard.py`

| Option | Default | Purpose |
|---|---|---|
| `--unit` | `seaweed-master.service` | Unit watched. |
| `--masters` | required | `ip:httpPort.grpcPort,...` of all masters, this one included. |
| `--self-ip` | required | This box's address in `--masters`. |
| `--interval` | `30` | Probe interval, seconds. |
| `--timeout` | `10` | Per-probe timeout, seconds. |
| `--down` | `180` | Silence before the guard may act. |
| `--stagger` | `20` | Extra seconds per index in the master list. |
| `--cooldown` | `1800` | Minimum time between restarts, seconds. |
| `--max-restarts` | `3` | Restart limit per 24 hours. |
| `--quit-wait` | `30` | Wait after `SIGQUIT` before `SIGKILL`. |
| `--start-wait` | `120` | Wait for the master to answer again. |
| `--state` | `~/cold/status/swfs-master-guard.json` | Persistent restart timestamps. |
| `--observe` | off | Log the decision and act on nothing. |

### `swfs-docker-guard.py`

| Option | Default | Purpose |
|---|---|---|
| `--observe` | off | Log the process tree that would be stopped and stop nothing. |

### `swfs-maint.sh`

Usage: `swfs-maint.sh scrub|cleanup --weed P --masters M --node H:P.G --index N --boxes N --data DIR --service UNIT [--apply] [--threshold 0.3]`.

| Option | Default | Purpose |
|---|---|---|
| `scrub` (positional) | required | Check this box's EC shards and repair checksum mismatches. |
| `cleanup` (positional) | required | Decode, vacuum and re-encode EC volumes whose deleted share exceeds the threshold. |
| `--apply` | off | Perform the work; otherwise dry-run. |
| `--threshold` | `0.3` | Deleted-share threshold for cleanup. |
| `--weed` | required | `weed` binary. |
| `--masters` | required | Master list. |
| `--node` | required | This box's node address. |
| `--index` | required | Box index in the ring. |
| `--boxes` | `7` | Number of boxes (also the expected volume-server count). |
| `--data` | required | Volume data directory. |
| `--service` | `seaweed-volume.service` | Volume unit stopped while a shard is replaced. |

Both modes take a per-box lock (`flock`) and the `weed shell` lock, and refuse to repair while a volume server is missing
or an EC volume has fewer than 14 shards.

## `swfs-tool` (Rust crate)

`tools/swfs-tool` is a Rust binary for a fleet checkout that holds `catalog/cld.toml` and an `ansible/` tree; neither is
shipped in this collection. It has no cargo features and contains no `unsafe` code (`#![forbid(unsafe_code)]`).

| Command / option | Default | Purpose |
|---|---|---|
| `--root <DIR>` (global) | nearest parent of the cwd holding `catalog/cld.toml` | Repository root. |
| `roll [--check] BOX [BOX ...]` | - | Rolling apply of the volume playbook, one box at a time. |
| `roll --check` | off | Add `--check` to ansible-playbook; also enabled by `SWFS_ROLL_CHECK=1`. |
| `verify-identities` | - | Read-only check that every declared S3 identity exists on every box. |
| `verify-s3 --config <FILE>` | - | Judge a versitygw by outcome from a TOML description. |

| Environment variable | Purpose |
|---|---|
| `SWFS_ROLL_CHECK` | `1` is an alias of `roll --check`. |
| `SWFS_PLAYBOOK` | Playbook path/name; defaults to `corbet.cswd.seaweedfs_volume`. |
| `HOME` | Root of the cluster lock `~/.local/state/swfs-tool/lock`; required by a real roll. |

`roll` derives the master list from `ansible/inventory/group_vars/swfs.yml` (`seaweed_master_boxes`), the per-box ports
from `ansible/inventory/host_vars/<box>.yml` and the eth0 address from `ansible/facts/<box>.json`. It installs/refreshes
the collections at the commits of `ansible/requirements.yml` into `<root>/ansible/collections`, runs `./run` with
`CPMD_AUTH=key` and `CRFS_AUTH=key`, and prints `ok=`/`FAILED`/`fatal` playbook lines plus `== <box> <time>` and
`roll done`. Exit codes: `2` for a missing box list, `1` for an unhealthy start, an unhealthy cluster after a box, or a
missing identity.

`verify-s3` reads a TOML file with these keys:

| Key | Default | Purpose |
|---|---|---|
| `service` | required | `namespace/service` of the gateway, resolved through `kubectl`. |
| `root_secret` | required | Kubernetes Secret with the root `access_key`/`secret_key`. |
| `data_dir` | required | Bucket root on the host. |
| `stamp` | none | Epoch stamp file written only when every check passes. |
| `kubectl` | `kubectl` | kubectl command, for example `k3s kubectl`. |
| `bucket` | required | Array of bucket tables (see below). |
| `bucket_set` | `[]` | Array of `{prefix, dataset, exclude}` sets derived from `data_dir`. |
| `source` | none | Source-cluster table (see below). |

A `bucket` table has `name` (required), `secret` (optional), `dataset` (default `false`) and `pending` (default
`false`). A `source` table has `endpoint`, `sops_file`, `age_key_file`, `name_prefix` (all required), `dataset`
(default `false`), `exclude` (default `[]`) and `pending_hours` (default `36`).

## Minimal usage

```yaml
# group_vars/swfs.yml
seaweed_master: "192.0.2.10:9333"
seaweed_http_port: 8080
seaweed_grpc_port: 18080
seaweed_ca_cert_file: files/ca.crt
seaweed_ca_key_sops_file: secrets/ca.sops.yaml
```

```sh
ansible-galaxy collection install git+https://git.corbet.ch/corbet-infra/cswd.git
ansible-playbook corbet.cswd.seaweedfs_volume -e target=host-a --check --diff
ansible-playbook corbet.cswd.seaweedfs_volume -e target=host-a
ansible-playbook corbet.cswd.seaweedfs_volume -e target=host-a -e seaweedfs_volume_start=true
```

The first run installs and configures; the last one starts (and restarts on change) the enabled units.

## Integration with the family

- `galaxy.yml` declares `corbet.cpmd >= 0.1.0`; the role calls `corbet.cpmd.tls` for the leaf certificate and the
  `corbet.cpmd.sops` lookup for JWT and S3 credentials.
- The production `weed` build with the patches under `patches/` is defined by the Nix derivation in the nix-level
  repository (`nixs3-corbet-ch`), which consumes this collection (see `patches/rig/README.md`).
- `swfs-tool` is used from a fleet checkout that provides `catalog/cld.toml` and the `ansible/` inventory; it runs the
  playbook this collection ships.

## Build and tests

The collection itself has no build step. Install it with `ansible-galaxy collection install ...` (see above).

Python helper tests (`unittest.TestCase` modules under `tests/unit`):

```sh
python3 -m pytest tests/unit
# or
python3 -m unittest discover -s tests/unit
```

Rust tool:

```sh
cd tools/swfs-tool
cargo build --release
cargo test
```

Run `tools/leak-scan.sh PATTERNS_FILE` before a push of this public repository. It runs the published `leak-scan`
of `corbet-forge/cidx` with a caller-supplied pattern file in `leakscan` syntax (`<kind> <regex>` per line, file kept
outside this repository), and exits `2` without a patterns file. It no longer invokes `gitleaks` or built-in key greps.

## Releases

A release is two files and a `SHA256SUMS` file on the forge's release page, built from the tagged commit by
`.ci/release-build.sh`, only when one is dispatched:

- `swfs-tool-v<version>-x86_64-unknown-linux-musl`: `swfs-tool` as one static Linux binary. It needs no libraries at run
  time: download it, compare its checksum, and run it (`swfs-tool --version` names the release).
- `seaweedfs-cw-<seaweedfs version>-<patch level>-linux-amd64.tar.gz`: SeaweedFS built from the upstream tag with the
  patches of `patches/`, in the layout of upstream's own `linux_amd64.tar.gz` (`weed`, a static binary, beside `LICENSE` and
  the patches). `patches/seaweedfs.pin` names the tag, its source archive with the archive's checksum, the patch level and
  the patches in the order they apply; `weed version` names the build (`4.51 153ab668c997-cw2`). The role installs it
  through `seaweed_download_url` and `seaweed_sha256` (the release's `SHA256SUMS` line). The release job runs the tests of
  the patched code before it builds.

## Limits and known issues

- Debian bookworm and x86_64 are assumed (the role downloads `linux_amd64`); `systemd --user` is used throughout.
- cgroup v1 on the boxes: `MemoryMax` in a user unit is not enforced, so the role sets `GOMEMLIMIT`, `LimitDATA` where
  configured and `OOMScoreAdjust` (kill order: S3 gateway, filer, volume, master last).
- Filer metadata is aggregated between filers by SeaweedFS itself; the S3 gateway takes the distributed object-write lock
  for every write (see `docs-draft-seaweedfs-issue.md`).
- The `swfs-filerwatch` event log is written under `~/.local/state/crfs` for compatibility with existing boxes.
- The free SeaweedFS erasure coding is fixed 10+4 and needs 14 volume servers; below that the maintenance guard refuses to
  repair and replication is used.
- `tools/set-namespace <new>` rewrites every fully qualified name of the sibling collections (`cpmd`, `crfs`, `cswd`) and
  the namespace in `galaxy.yml`.

## Patches and tools

- `patches/upload-slot-wait-bound.patch` - bounds the S3 upload-slot wait (upstream issue
  seaweedfs/seaweedfs#12496).
- `patches/volume-heartbeat-liveness.patch` - a volume server probes its heartbeat peer and drops a silent master.
- `patches/seaweedfs.pin` - the SeaweedFS tag the patches apply to and how the release builds it.
- `patches/rig/` - test rig for the second patch: `master-hang-hook.patch` makes a master alive-but-silent, and
  `rig.sh` / `rigcheck.py` run the comparison. The hook is never part of a production build.
- `tools/swfs-tool/` - the Rust crate described above.
- `docs-draft-seaweedfs-issue.md` - draft description of the filer lock-ring problem.

## License

LGPL-3.0-or-later (`LICENSE`, plus the GPL-3.0 it refers to in `COPYING`).
