# SPDX-License-Identifier: LGPL-3.0-or-later
import json
import os
import subprocess
import sys
import tempfile
import unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
SCRIPT = os.path.join(REPO, "playbooks", "o11y-box-agent", "gen-config.py")
PLAYBOOK = os.path.join(REPO, "playbooks", "o11y_box_agent.yml")

FIXTURE = {
    "devices": {
        "seed": "floor-noswfs",
        "cld-6": "full",
    },
    "variants": {
        "floor": {
            "node_exporter_args": ["--collector.disable-defaults", "--collector.uname"],
            "otelcol": {
                "receivers": {
                    "prometheus": {
                        "config": {
                            "scrape_configs": [
                                {"job_name": "node", "static_configs": [{"targets": ["@EXPORTER@"]}]},
                                {"job_name": "seaweedfs", "static_configs": [{"targets": ["127.0.0.1:@MASTER_PORT@"]}]},
                            ]
                        }
                    }
                },
                "service": {"extensions": ["@HOME@/o11y-agent/relay-token"]},
                "@DEVICE@-meta": {"device": "@DEVICE@"},
            },
        },
        "floor-noswfs": {
            "node_exporter_args": ["--collector.disable-defaults", "--collector.cpu"],
            "otelcol": {
                "receivers": {
                    "prometheus": {
                        "config": {
                            "scrape_configs": [
                                {"job_name": "node", "static_configs": [{"targets": ["@EXPORTER@"]}]},
                            ]
                        }
                    }
                },
                "service": {"extensions": ["@HOME@/o11y-agent/relay-token"]},
                "device": "@DEVICE@",
            },
        },
        "full": {
            "node_exporter_args": ["--collector.disable-defaults", "--collector.cpu", "--collector.diskstats"],
            "otelcol": {
                "receivers": {
                    "prometheus": {
                        "config": {
                            "scrape_configs": [
                                {"job_name": "node", "static_configs": [{"targets": ["@EXPORTER@"]}]},
                                {"job_name": "seaweedfs", "static_configs": [{"targets": ["127.0.0.1:@MASTER_PORT@"]}]},
                            ]
                        }
                    }
                },
                "service": {"extensions": ["@HOME@/o11y-agent/relay-token"]},
                "device": "@DEVICE@",
            },
        },
    },
}


def run_gen(*args, env=None):
    return subprocess.run(
        [sys.executable, SCRIPT, *args],
        capture_output=True,
        text=True,
        env=env,
    )


class GenConfigTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.fixture_path = os.path.join(self._tmp.name, "cld.json")
        with open(self.fixture_path, "w", encoding="utf-8") as fh:
            json.dump(FIXTURE, fh)

    def tearDown(self):
        self._tmp.cleanup()

    def test_node_exporter_args_variants_and_fallback(self):
        r_seed = run_gen("--source", self.fixture_path, "--node-exporter-args", "seed")
        self.assertEqual(r_seed.returncode, 0, r_seed.stderr)
        self.assertEqual(r_seed.stdout.strip(), "--collector.disable-defaults --collector.cpu")

        r_cld = run_gen(f"--source={self.fixture_path}", "--node-exporter-args", "cld-6")
        self.assertEqual(r_cld.returncode, 0, r_cld.stderr)
        self.assertEqual(
            r_cld.stdout.strip(),
            "--collector.disable-defaults --collector.cpu --collector.diskstats",
        )

        r_fb = run_gen("--node-exporter-args", "unknown-box", "--source", self.fixture_path)
        self.assertEqual(r_fb.returncode, 0, r_fb.stderr)
        self.assertEqual(r_fb.stdout.strip(), "--collector.disable-defaults --collector.uname")

    def test_seed_noswfs_without_and_with_empty_master_port(self):
        for extra in ((), ("",)):
            with self.subTest(extra=extra):
                r = run_gen("--source", self.fixture_path, "seed", "19100", "/srv/box", *extra)
                self.assertEqual(r.returncode, 0, r.stderr)
                cfg = json.loads(r.stdout)
                self.assertEqual(cfg["device"], "seed")
                self.assertEqual(cfg["service"]["extensions"], ["/srv/box/o11y-agent/relay-token"])
                scrapes = cfg["receivers"]["prometheus"]["config"]["scrape_configs"]
                self.assertEqual(len(scrapes), 1)
                self.assertEqual(scrapes[0]["static_configs"][0]["targets"], ["127.0.0.1:19100"])

    def test_cld_box_with_master_port(self):
        r = run_gen("--source", self.fixture_path, "cld-6", "19100", "/srv/box", "19333")
        self.assertEqual(r.returncode, 0, r.stderr)
        cfg = json.loads(r.stdout)
        self.assertEqual(cfg["device"], "cld-6")
        scrapes = cfg["receivers"]["prometheus"]["config"]["scrape_configs"]
        self.assertEqual(scrapes[1]["static_configs"][0]["targets"], ["127.0.0.1:19333"])

    def test_unknown_box_falls_back_to_floor_and_fills_dict_keys(self):
        r = run_gen("--source", self.fixture_path, "box-9", "19100", "/srv/box", "19333")
        self.assertEqual(r.returncode, 0, r.stderr)
        cfg = json.loads(r.stdout)
        self.assertIn("box-9-meta", cfg)
        self.assertEqual(cfg["box-9-meta"], {"device": "box-9"})
        self.assertNotIn("@DEVICE@-meta", cfg)

    def test_cld_variant_refuses_missing_master_port(self):
        for extra in ((), ("",)):
            with self.subTest(extra=extra):
                r = run_gen("--source", self.fixture_path, "cld-6", "19100", "/srv/box", *extra)
                self.assertNotEqual(r.returncode, 0)
                self.assertIn("scrapes the SeaweedFS master, but no master port was given", r.stderr)

    def test_env_var_source_override(self):
        env = dict(os.environ)
        env["O11Y_COLLECTOR_CATALOG"] = self.fixture_path
        r = run_gen("--node-exporter-args", "seed", env=env)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout.strip(), "--collector.disable-defaults --collector.cpu")

    def test_missing_source_fails_cleanly_with_hint(self):
        env = dict(os.environ)
        env.pop("O11Y_COLLECTOR_CATALOG", None)
        missing = os.path.join(self._tmp.name, "does-not-exist.json")
        for args in (("--node-exporter-args", "seed"), ("--source", missing, "--node-exporter-args", "seed")):
            with self.subTest(args=args):
                r = run_gen(*args, env=env)
                self.assertNotEqual(r.returncode, 0)
                self.assertIn("--source", r.stderr)
                self.assertNotIn("Traceback", r.stderr)

    def test_leftover_placeholder_rejected(self):
        r = run_gen("--source", self.fixture_path, "seed", "19100", "/srv/@DEVICE@")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("placeholders left in the config", r.stderr)

    def test_playbook_wires_source_and_scrubs_private_references(self):
        with open(PLAYBOOK, encoding="utf-8") as fh:
            text = fh.read()
        self.assertGreaterEqual(text.count("--source"), 2)
        self.assertIn("o11y_collector_catalog", text)
        self.assertIn("o11y_relay_sops_file", text)
        self.assertNotIn("agents/knowledge/" + "secrets", text)
        self.assertNotIn("Yv" + "es", text)


if __name__ == "__main__":
    unittest.main()
