#!/usr/bin/env python3
"""Collector config of a cld box: the fleet's one shape, generated in infra (lib/collectors/cld.nix -> catalog/collectors/cld.json, a committed derived file)
for both values of the registry's `collection`; this script picks the box's variant ("floor" when the registry does not name the box) and only fills in its
own values. A box that is no SeaweedFS member (seed) has a "-noswfs" variant and no master port (the playbook passes "", which its pipe drops).
usage: gen-config.py [--source <cld.json>] <device> <node_exporter_port> <home> [<seaweedfs_master_http_port>]   -> JSON (valid YAML) on stdout
       gen-config.py [--source <cld.json>] --node-exporter-args <device>                                       -> node_exporter's arguments, one line (the unit template's ExecStart)"""
import json, os, sys

DEFAULT_SOURCE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "catalog", "collectors", "cld.json")


def load_catalog(source):
    try:
        with open(source, encoding="utf-8") as fh:
            return json.load(fh)
    except FileNotFoundError:
        sys.exit(f"gen-config.py: collector catalog not found: {source} (pass --source <path/to/cld.json>)")


def variant(generated, dev):
    return generated["variants"][generated["devices"].get(dev, "floor")]


def fill(v, values):
    if isinstance(v, str):
        for k, x in values.items():
            v = v.replace(k, x)
        return v
    if isinstance(v, list):
        return [fill(x, values) for x in v]
    if isinstance(v, dict):
        return {fill(k, values): fill(x, values) for k, x in v.items()}
    return v


def parse_args(argv):
    source = os.environ.get("O11Y_COLLECTOR_CATALOG") or DEFAULT_SOURCE
    rest = []
    i = 0
    while i < len(argv):
        arg = argv[i]
        if arg == "--source":
            if i + 1 >= len(argv) or not argv[i + 1]:
                sys.exit("gen-config.py: --source requires a non-empty path")
            source = argv[i + 1]
            i += 2
        elif arg.startswith("--source="):
            value = arg.split("=", 1)[1]
            if not value:
                sys.exit("gen-config.py: --source requires a non-empty path")
            source = value
            i += 1
        else:
            rest.append(arg)
            i += 1
    return source, rest


def render_node_exporter_args(generated, dev):
    return " ".join(variant(generated, dev)["node_exporter_args"])


def render_otelcol_config(generated, dev, port, home, master_port=""):
    values = {"@DEVICE@": dev, "@EXPORTER@": f"127.0.0.1:{port}", "@HOME@": home, "@MASTER_PORT@": master_port}
    if not master_port and "@MASTER_PORT@" in json.dumps(variant(generated, dev)["otelcol"]):
        sys.exit(f"gen-config.py: {dev}'s variant scrapes the SeaweedFS master, but no master port was given")
    cfg = fill(variant(generated, dev)["otelcol"], values)
    left = [k for k in values if k in json.dumps(cfg)]
    if left:
        sys.exit(f"gen-config.py: placeholders left in the config: {left}")
    return json.dumps(cfg, indent=1)  # JSON is YAML; the Collector reads it, and no module beyond the standard library is needed


def main(argv=None):
    source, args = parse_args(sys.argv[1:] if argv is None else argv)
    generated = load_catalog(source)
    if args[0:1] == ["--node-exporter-args"]:
        if len(args) != 2:
            sys.exit("gen-config.py: --node-exporter-args requires <device>")
        print(render_node_exporter_args(generated, args[1]))
        return 0
    if len(args) not in (3, 4):
        sys.exit("gen-config.py: usage: [--source <cld.json>] <device> <node_exporter_port> <home> [<seaweedfs_master_http_port>]")
    dev, port, home = args[0:3]
    master_port = args[3] if len(args) > 3 else ""
    print(render_otelcol_config(generated, dev, port, home, master_port))
    return 0


if __name__ == "__main__":
    sys.exit(main())
