#!/usr/bin/env python3
"""Collector config of a cld box: the fleet's one shape, generated in infra (lib/collectors/cld.nix -> catalog/collectors/cld.json, a committed derived file)
for both values of the registry's `collection`; this script picks the box's variant ("floor" when the registry does not name the box) and only fills in its
own values. A box that is no SeaweedFS member (seed) has a "-noswfs" variant and no master port (the playbook passes "", which its pipe drops).
usage: gen-config.py <device> <node_exporter_port> <home> [<seaweedfs_master_http_port>]   -> JSON (valid YAML) on stdout
       gen-config.py --node-exporter-args <device>                                       -> node_exporter's arguments, one line (the unit template's ExecStart)"""
import json, os, sys

SOURCE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "catalog", "collectors", "cld.json")
generated = json.load(open(SOURCE))

def variant(dev):
    return generated["variants"][generated["devices"].get(dev, "floor")]


if sys.argv[1:2] == ["--node-exporter-args"]:
    print(" ".join(variant(sys.argv[2])["node_exporter_args"]))
    sys.exit(0)

dev, port, home = sys.argv[1:4]
master_port = sys.argv[4] if len(sys.argv) > 4 else ""
values = {"@DEVICE@": dev, "@EXPORTER@": f"127.0.0.1:{port}", "@HOME@": home, "@MASTER_PORT@": master_port}
if not master_port and "@MASTER_PORT@" in json.dumps(variant(dev)["otelcol"]):
    sys.exit(f"gen-config.py: {dev}'s variant scrapes the SeaweedFS master, but no master port was given")


def fill(v):
    if isinstance(v, str):
        for k, x in values.items():
            v = v.replace(k, x)
        return v
    if isinstance(v, list):
        return [fill(x) for x in v]
    if isinstance(v, dict):
        return {fill(k): fill(x) for k, x in v.items()}
    return v


cfg = fill(variant(dev)["otelcol"])
left = [k for k in values if k in json.dumps(cfg)]
if left:
    sys.exit(f"gen-config.py: placeholders left in the config: {left}")
print(json.dumps(cfg, indent=1))  # JSON is YAML; the Collector reads it, and no module beyond the standard library is needed
