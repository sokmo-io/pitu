"""Run with python3 -m unittest discover -s tests/conformance."""
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import h2spec


class Comparison(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.report = Path(folder.name, "report.xml")
        self.table = Path(folder.name, "known.toml")
        self.table.write_text("""
[[difference]]
engine = "pitu-http"
package = "http2/5.1"
classname = "closed"
what = "Pitu ignores the frame."
why = "It may still be on its way."
""")
        self.known = h2spec.differences(self.table)

    def write_report(self, result="", others=145):
        first = f'<testcase package="http2/5.1" classname="closed">{result}</testcase>'
        rest = "".join(f'<testcase package="generic/1" classname="case {i}"/>'
                       for i in range(others))
        self.report.write_text(f'<testsuites><testsuite>{first}</testsuite>'
                               f'<testsuite>{rest}</testsuite></testsuites>')

    def test_only_the_named_engine_may_fail(self):
        for result in ("<error/>", "<failure>wrong frame</failure>"):
            with self.subTest(result=result):
                self.write_report(result)
                h2spec.compare(self.report, self.known["pitu-http"], 1)
                with self.assertRaisesRegex(ValueError, "unexpected.*http2/5.1.*closed"):
                    h2spec.compare(self.report, self.known["hyper"], 1)

    def test_a_known_failure_now_passes(self):
        self.write_report()
        h2spec.compare(self.report, self.known["hyper"], 0)
        with self.assertRaisesRegex(ValueError, "passed.*closed"):
            h2spec.compare(self.report, self.known["pitu-http"], 0)

    def test_a_change_of_section_or_name_is_two_differences(self):
        self.write_report("<error/>")
        for other in [("http2/5.2", "closed"), ("http2/5.1", "Closed")]:
            with self.subTest(other=other):
                with self.assertRaises(ValueError) as error:
                    h2spec.compare(self.report, {other}, 1)
                self.assertIn("unexpected", str(error.exception))
                self.assertIn("missing", str(error.exception))

    def test_count_actual_cases(self):
        for others in (0, 144, 146):
            with self.subTest(others=others):
                self.write_report(others=others)
                with self.assertRaisesRegex(ValueError, "146"):
                    h2spec.compare(self.report, set(), 0)

    def test_missing_empty_and_cut_off_reports(self):
        with self.assertRaises(FileNotFoundError):
            h2spec.compare(self.report, set(), 0)
        for xml in ("", '<testsuites><testsuite tests="146"/></testsuites>',
                    "<testsuites><testsuite>"):
            with self.subTest(xml=xml):
                self.report.write_text(xml)
                with self.assertRaises(ValueError):
                    h2spec.compare(self.report, set(), 0)

    def test_no_duplicate_or_skipped_case_can_stand_in_for_another(self):
        self.write_report("<skipped/>")
        with self.assertRaisesRegex(ValueError, "skipped"):
            h2spec.compare(self.report, set(), 0)
        self.write_report(others=146)
        self.report.write_text(self.report.read_text().replace('case 145"', 'case 0"'))
        with self.assertRaisesRegex(ValueError, "duplicate"):
            h2spec.compare(self.report, set(), 0)

    def test_an_exit_status_must_agree_with_the_report(self):
        self.write_report()
        with self.assertRaisesRegex(ValueError, "status"):
            h2spec.compare(self.report, set(), 1)
        self.write_report("<failure/>")
        for status in (0, -9):
            with self.subTest(status=status), self.assertRaisesRegex(ValueError, "status"):
                h2spec.compare(self.report, self.known["pitu-http"], status)

    def test_no_entry_can_go_unchecked(self):
        row = self.table.read_text()
        for text in (row + row, row.replace("pitu-http", "typo"), row.replace("why =", "how =")):
            with self.subTest(text=text):
                self.table.write_text(text)
                with self.assertRaises(ValueError):
                    h2spec.differences(self.table)


class Destination(unittest.TestCase):
    def test_only_loopback(self):
        with patch("socket.getaddrinfo", return_value=[(None, None, None, None, ("127.0.0.1", 0))]):
            h2spec.check_host()
        for addresses in [[], ["192.0.2.1"], ["127.0.0.1", "::1"]]:
            answers = [(None, None, None, None, (ip, 0)) for ip in addresses]
            with self.subTest(addresses=addresses), patch("socket.getaddrinfo", return_value=answers):
                with self.assertRaisesRegex(ValueError, "127.0.0.1 h2spec.test.*hosts"):
                    h2spec.check_host()
