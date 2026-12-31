"""Run both command lines without a network or a suite installed."""

import json
import runpy
import sys
import unittest
from pathlib import Path
from subprocess import CompletedProcess
from tempfile import TemporaryDirectory
from unittest.mock import patch

import common
import h2spec
import http11probe


class Bare(unittest.TestCase):
    def run_suite(self, runner, protocol, suite):
        def start(command, stderr):
            self.assertEqual(command, ["example", protocol])
            stderr.write(b"Listening on http://127.0.0.1:4321, ready\n")
            stderr.flush()
            return process

        path = runner.__file__
        if protocol == "http2":
            known = h2spec.differences(Path(path).with_suffix(".toml"))["pitu-http"]
        else:
            known = http11probe.read_known(Path(path).with_suffix(".toml"))["bare"]

        def report(command, **options):
            path = Path(command[-1])
            if protocol == "http2":
                failed = "".join(f'<testcase package="{p}" classname="{n}"><failure/></testcase>'
                                 for p, n in known)
                passed = "".join(f'<testcase package="other" classname="{i}"/>'
                                 for i in range(h2spec.TESTS - len(known)))
                path.write_text(f"<testsuites><testsuite>{failed}{passed}</testsuite></testsuites>")
            else:
                results = [{"id": key, "verdict": value} for key, value in known.items()]
                results.extend({"id": str(i), "verdict": "Pass"} for i in range(261 - len(results)))
                path.write_text(json.dumps({"results": results}))
            return CompletedProcess(command, int(protocol == "http2" and bool(known)))

        with (
            patch.object(sys, "argv", [path, "--bare", "example", suite]),
            patch.object(common, "application", side_effect=AssertionError),
            patch("socket.getaddrinfo", side_effect=AssertionError),
            patch("subprocess.Popen") as process,
            patch("subprocess.run", side_effect=report) as run,
            patch("signal.signal"),
        ):
            process.side_effect = start
            process.__enter__.return_value = process
            process.poll.return_value = None
            with self.assertRaises(SystemExit) as result:
                runpy.run_path(path, run_name="__main__")
            self.assertEqual(result.exception.code, 0)
            process.terminate.assert_called_once()
            run.assert_called_once()
            return run.call_args.args[0], known

    def test_h2spec_uses_prior_knowledge_and_the_same_stream_rules(self):
        command, known = self.run_suite(h2spec, "http2", "h2spec")
        self.assertEqual(command[:-1], ["h2spec", "-h", "127.0.0.1", "-p", "4321",
                                        "-o", "3", "-j"])
        self.assertTrue(known)

    def test_probe_checks_the_engine_without_site_routing(self):
        command, known = self.run_suite(http11probe, "http1", "probe.dll")
        self.assertEqual(command[:-1], ["dotnet", "probe.dll", "--host", "127.0.0.1",
                                        "--port", "4321", "--output"])
        self.assertEqual(known["COMP-HTTP12-VERSION"], "Warn")
        self.assertNotIn("COMP-HOST-IPV6", known)
        self.assertNotIn("SMUG-ABSOLUTE-URI-HOST-MISMATCH", known)
        self.assertNotIn("SMUG-CL-TE-BOTH", known)

    def test_pitu_still_checks_both_engines_with_an_application(self):
        with patch.object(common, "application") as application:
            application.return_value.__enter__.return_value = 4321
            with common.targets(False) as (targets, port):
                self.assertEqual(targets, ("hyper", "pitu-http"))
                self.assertEqual(port, 4321)
        known = http11probe.read_known(Path(http11probe.__file__).with_suffix(".toml"))
        for engine in targets:
            self.assertEqual(known[engine]["COMP-HOST-IPV6"], "Warn")
            self.assertEqual(known[engine]["COMP-HTTP12-VERSION"], "Warn")
        self.assertEqual(known["hyper"]["SMUG-CL-TE-BOTH"], "Warn")
        self.assertNotIn("SMUG-CL-TE-BOTH", known["pitu-http"])

    def test_probe_additions_are_local_and_cannot_replace_shared_rules(self):
        with TemporaryDirectory() as directory:
            path = Path(directory, "http11probe.toml")
            extra = path.with_name("http11probe-bare.toml")
            row = """[[known]]
engines = ["bare"]
verdict = "Warn"
[[known.group]]
ids = ["extra"]
reason = "Only in the example."
"""
            path.write_text(row.replace('"bare"', '"pitu-http", "bare"').replace("extra", "shared"))
            extra.write_text(row)
            known = http11probe.read_known(path)
            self.assertEqual(known["bare"], {"shared": "Warn", "extra": "Warn"})
            self.assertEqual(known["pitu-http"], {"shared": "Warn"})
            for invalid in (row.replace("extra", "shared"), row.replace("Only in the example.", ""),
                            row.replace("bare", "hyper")):
                extra.write_text(invalid)
                with self.assertRaises(ValueError):
                    http11probe.read_known(path)
