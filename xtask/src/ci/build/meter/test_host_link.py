"""使用合成的进程关系和独立临时文件检验观察边界，不编译 Host。"""
import importlib.util
import json
from pathlib import Path
import tempfile
import threading
import unittest
from unittest.mock import patch


spec = importlib.util.spec_from_file_location("host_link", Path(__file__).with_name("host_link.py"))
link = importlib.util.module_from_spec(spec)
spec.loader.exec_module(link)


class HostLink(unittest.TestCase):
    def setUp(self):
        self.release = Path("/isolated/release")
        self.output = str(self.release / "deps/cm-0123456789abcdef")
        self.rows = {1: (0, "cargo"), 2: (1, "rustc"), 3: (2, "cc"),
                     4: (3, "collect2"), 5: (4, "rust-lld")}
        self.args = {
            2: ["--crate-name", "cm", "--crate-type=bin", "--emit=dep-info,link",
                "--out-dir", str(self.release / "deps"), "-C", "extra-filename=-0123456789abcdef",
                "-Copt-level=3", "-C", "codegen-units=4", "--extern", "private"],
            3: ["-fuse-ld=lld", "-o", self.output], 5: ["-o", self.output],
        }
        self.tools = {2: "rustc", 3: "gcc", 5: "rust-lld"}

    def sample(self, clock=None):
        def stamp(pid):
            return self.rows[pid][0], pid

        with patch.object(link, "stamp", clock or stamp), patch.object(link, "argv", self.args.get), \
             patch.object(link, "identity", lambda f: int(f.parent.name)), \
             patch.object(link.subprocess, "run", side_effect=AssertionError):
            return link.inspect(1, (0, 1), 5, self.rows, self.release)

    def test_selected_descendants_only(self):
        key, output, keys, evidence = self.sample()
        self.assertEqual((key, output), ((5, 5), Path(self.output)))
        self.assertEqual(keys, [2, 3, 5])
        self.assertTrue(evidence["fuse_ld_lld"] and evidence["codegen_units_4"])
        self.assertFalse(evidence["target_explicit"] or evidence["icf_safe"])
        self.assertNotIn("private", json.dumps(evidence))
        self.args[2][1] = "other"
        self.assertIsNone(self.sample())
        self.rows[2] = (9, "rustc")
        self.args.clear()
        self.assertIsNone(self.sample())

    def test_reused_pid(self):
        times = iter([5, 6])
        self.assertIsNone(self.sample(lambda p: (self.rows[p][0], next(times) if p == 5 else p)))

    def test_pack_relative_relocs_requires_z_option(self):
        for flags, expected in [
            (["pack-relative-relocs"], False),
            (["-z", "relro", "pack-relative-relocs"], False),
            (["--", "-zpack-relative-relocs"], False),
            (["-z", "pack-relative-relocs"], True),
            (["-zpack-relative-relocs"], True),
        ]:
            self.args[5] = ["-o", self.output, *flags]
            self.assertEqual(self.sample()[-1]["pack_relative_relocs"], expected)

    def test_rejects_response_files_and_other_output(self):
        self.args[5].append("@private")
        with self.assertRaises(ValueError):
            self.sample()
        self.args[5] = ["-o", self.output + ".other"]
        with self.assertRaises(ValueError):
            self.sample()

    def test_requires_same_output_identity(self):
        with tempfile.TemporaryDirectory() as tmp:
            release = Path(tmp).resolve()
            output, host = release / "output", release / "cm"
            output.write_bytes(b"fixture")
            host.hardlink_to(output)
            seen = {link.identity(output)[:2]}
            result = link.finish(output, release, {}, seen)
            self.assertEqual(result["output_sha256"], link.digest(host))
            self.assertTrue(result["output_seen"])
            self.assertFalse(link.finish(output, release, {}, set())["output_seen"])
            host.unlink()
            host.write_bytes(output.read_bytes())
            with self.assertRaises(ValueError):
                link.finish(output, release, {}, seen)
            output.rename(release / "old")
            output.hardlink_to(host)
            self.assertTrue(output.samefile(host))
            with self.assertRaises(ValueError):
                link.finish(output, release, {}, seen)

    def observe(self):
        metrics = link.runpy.run_path(str(Path(link.__file__).resolve().parents[2] / "resources.py"))
        done = threading.Event()
        done.set()
        order = []
        intervals = metrics["link_intervals"]

        def measured(samples, period):
            result = intervals(samples, period)
            order.append("sampled")
            return result

        def inventory(keys):
            order.append("inventory")
            self.assertEqual(keys, [2, 3, 5])
            return self.tools

        rows = [(pid, parent, name, 0, 0) for pid, (parent, name) in self.rows.items()]
        metrics.update(stop_signal=lambda: done, process_table=lambda: rows, link_intervals=measured)
        with tempfile.TemporaryDirectory() as tmp, patch.object(Path, "cwd", return_value=Path(tmp)), \
             patch.object(link.runpy, "run_path", return_value=metrics), \
             patch.object(link.os, "getpid", return_value=99), \
             patch.object(link, "inventory", inventory), \
             patch.object(link, "stamp", return_value=(link.os.getppid(), 1)), \
             patch.object(link, "inspect", lambda *args: (args[2], Path(tmp) / "output", [2, 3, 5], {})):
            return link.watch(1, 250), order

    def test_unmatched_tool_after_sampling(self):
        self.tools.pop(5)
        report, order = self.observe()
        self.assertEqual(order, ["sampled", "inventory"])
        self.assertEqual(report["reason"], "tool")
        self.assertNotIn("cm", report)

    def test_distinct_linkers_are_not_a_single_observation(self):
        self.rows[6] = (4, "ld")
        report, order = self.observe()
        self.assertEqual(order, ["sampled"])
        self.assertEqual(report["reason"], "ambiguous")
        self.assertNotIn("cm", report)


if __name__ == "__main__":
    unittest.main()
