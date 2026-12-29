"""Check the p99 words in RFC 0003 against the published rounds."""
import io
import json
import runpy
import unittest
from collections import defaultdict
from contextlib import redirect_stdout
from pathlib import Path

RESULTS = Path(__file__).resolve().parents[1] / "results"
VISITORS = RESULTS / "2026-12-24-visitor-engine"
with redirect_stdout(io.StringIO()) as report:
    judge = runpy.run_path(str(VISITORS / "judge.py"))


class P99(unittest.TestCase):
    def test_limit_before_rounding(self):
        for middle, low, high, expected in [
            (100, 98, 169, "Not decidable"),
            (104, 102, 105, "Met"),
            (105, 105, 105, "Met"),
            (105, 99, 105.01, "Not decidable"),
            (105.01, 98, 110, "Missed"),
        ]:
            with self.subTest(middle=middle, low=low, high=high):
                self.assertEqual(judge["word"]("p99", middle, low, high), expected)

    def test_visitor_report(self):
        lines = report.getvalue().splitlines()
        undecided = {line.split()[0] for line in lines
                     if " p99 " in line and line.endswith("Not decidable")}
        # The HTTP/2 control is printed but does not count towards the 13 cases.
        self.assertEqual(undecided, {"h1:100:16:1:1000", "h2:1:8:8"})
        self.assertEqual(report.getvalue(), (VISITORS / "limits.txt").read_text())

    def test_client_runs(self):
        for run, undecided, missed in [
            ("2026-12-23-pitu-http",
             {"h1:100:16:1", "h2:100:8:8:1000", "h1:1up100:16:1:1500"},
             {"h1:1up100:16:1", "h2:1:1000:1:4000"}),
            ("2026-12-23-pitu-http-uploads",
             {"h1:1:16:1", "h1:100:16:1", "h2:1:1000:1:4000"},
             {"h2:100:8:8:1000"}),
            ("2026-12-24-pitu-http-default",
             {"h2:1chunk100:8:8", "h1:100:16:1", "h2:100:8:8:1000"},
             set()),
            ("2026-12-24-pitu-http-default-2",
             {"h1:100:16:1", "h1:100:1000:1", "h2:1:1000:1:4000", "h2:100:8:8:1000"},
             set()),
        ]:
            with self.subTest(run=run):
                cells = defaultdict(lambda: defaultdict(dict))
                with (RESULTS / run / "duel.jsonl").open() as rows:
                    for row in map(json.loads, rows):
                        client = row["server"].partition("@")[2]
                        if client and not row["disturbed"]:
                            cells[row["cell"]][client][row["round"]] = row["p99"]
                words = defaultdict(set)
                for cell, pair in cells.items():
                    own, base = pair["pitu-http"], pair["hyper"]
                    ratios = [100 * own[r] / base[r] for r in sorted(own.keys() & base.keys())]
                    words[judge["word"]("p99", *judge["interval"](ratios))].add(cell)
                self.assertEqual((words["Not decidable"], words["Missed"]), (undecided, missed))


if __name__ == "__main__":
    unittest.main()
