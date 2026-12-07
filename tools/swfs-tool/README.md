# swfs-tool

> The `verify-s3` subcommand is generic (it judges any S3 gateway by outcome); the `roll` part drives the SeaweedFS volume playbook of this collection.

Rust replacement for `tools/swfs-roll.sh` (rolling apply) for a SeaweedFS cluster described by `catalog/cld.toml`.
Same flow, same messages, same exit codes; safe Rust only
(`#![forbid(unsafe_code)]`), no new Python or shell logic.

## Usage

Root defaults to the nearest parent of the cwd holding `catalog/cld.toml`:

```
swfs-tool [--root <dir>] roll [--check] box-N [box-M ...]
```

### roll

Rolling apply of the volume playbook, one box at a time, checked exactly like
swfs-roll.sh: derive `MASTERS` from `ansible/inventory/group_vars/swfs.yml`
(flow list `seaweed_master_boxes`), the per-box ports from
`ansible/inventory/host_vars/<box>.yml` and the eth0 address from
`ansible/facts/<box>.json`; `cluster_ok` needs 7 filers, 7 volume servers
and NVOTERS raft voters; `wait_healthy` tries 20 times, 15 s apart,
`cluster_ok` (no S3 write: the replication gate and its `health` bucket were dropped 2026-11-25). Prints only `ok=`/`FAILED`/`fatal` playbook
lines; `== <box> <time>` per box; `roll done` at the end.

`--check` (or `SWFS_ROLL_CHECK=1`) adds `--check` to ansible-playbook and
prints `changed=N` per box from the recap line; exit 0 only if every recap
shows `failed=0` and `unreachable=0`. Exit 2 on missing box list, 1 on
`not healthy before the roll; nothing changed` or
`STOP: cluster not healthy after <box>`.

Playbook: `$SWFS_PLAYBOOK` or corbet.cswd.seaweedfs_volume, the playbook the pinned collection ships (installed
at the commits of `ansible/requirements.yml` into `<root>/ansible/collections` at the start of every roll; it was a path in a cswd
working copy under `$HOME` until 2026-11-04, which does not exist on the deploy host).
All ansible runs use `./run` with argv vectors (no shell) in `<root>/ansible`
with `CPMD_AUTH=key`/`CRFS_AUTH=key`; the `$(id -u)` in the wrapper arg
expands on the box, not locally. Sleeps and retry intervals live in
`RollConfig` so tests run them at zero.

## Layout

- `main.rs` — clap CLI, root wiring, exit codes.
- `roll.rs` — the roll state machine behind the `Runner` trait, with fake-driven tests (healthy two-box roll, unhealthy start,
  unhealthy after box 1, `--check` output and exit codes).
- `runner.rs` — `./run` argv runner, root finder, fakes.
- `parse.rs` — pure parsers (catalog TOML, the three hand-read YAML/JSON
  shapes, weed-shell output, recap lines) plus a real-repo regression test.
- `sig.rs` — SigV4, tested against a vector from the old Python signer.
- `secret.rs` / `time_util.rs` — redacted secrets, UTC stamps.

### verify-identities

`swfs-tool verify-identities` (read-only, no lock) reads the identity names of `~/.seaweedfs/s3.json` on every box of `catalog/cld.toml`
and compares them with `seaweed_s3_app_identities` in `ansible/inventory/group_vars/swfs.yml`. Exit 1 prints `INCOMPLETE: <identity> missing on
<boxes>`. A real `roll` (not `--check`) runs the same check on ALL boxes at its end and exits 1 with `STOP: a declared S3 identity is
missing ...` instead of `roll done`'s silence, so a roll of a subset of the boxes can no longer pass for a complete rollout (2026-10-29:
`jfs-app` was rolled to box-0/2/4 only; the volume failed on the filers of the other nodes). A new jfs volume is complete when
`swfs-tool roll box-0 ... box-6` ends with `identities: N declared, present on all 7 boxes`.

