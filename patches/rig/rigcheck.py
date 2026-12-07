# one round of swfs-health's cluster check against the rig (the S3/marker half is unit-tested; here lag_probe is a stub that succeeds)
import importlib.util, json, sys, time
spec = importlib.util.spec_from_file_location("sh", sys.argv[1]); sh = importlib.util.module_from_spec(spec); spec.loader.exec_module(sh)
class A: pass
a = A(); a.weed = sys.argv[2]; a.masters = sys.argv[3]; a.bucket = "health"; a.cacert = None; a.expected_nodes = 2
sh.lag_probe = lambda *x, **k: (0.1, [])
sh.parse_filers = lambda t: 1
sh.weed_shell.__defaults__ = (int(sys.argv[4]),)   # shell timeout in the rig (production: 90 s)
state = sh.State(); t0 = time.time()
sh.cluster_check(state, a, "a", "s", "own", ["p1"])
d = json.loads(state.dump())
print("CHECK %3.0fs: topology_nodes=%s writable_volumes=%s filer_peers_not_answering=%s missing=%s" % (time.time() - t0, d.get("topology_nodes"), d.get("writable_volumes"), d.get("filer_peers_not_answering"), d.get("filer_peers_missing")))
