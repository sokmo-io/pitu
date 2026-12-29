"""Run with python3 -m unittest discover -s bench/https."""
import io, json, runpy, subprocess, sys, tempfile, unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

import run


class Failures(unittest.TestCase):
    def test_check_ends_with_an_error_when_something_broke(self):
        row = {"answers": 5, "bytes": 0, "failed": 3, "kinds": {}}
        result = subprocess.CompletedProcess([], 0, json.dumps(row), "")
        with tempfile.TemporaryDirectory() as state, redirect_stdout(io.StringIO()) as output:
            Path(state, run.APP + ".log").touch()
            with patch.multiple(run, STATE=state, prepare=lambda: None, start=lambda _: None,
                                stop=lambda: None, sh=lambda _: subprocess.CompletedProcess([], 0, "active")), \
                 patch.object(subprocess, "run", return_value=result), \
                 patch.object(sys, "argv", ["check.py", "1", "pitu", "h1:1:1"]):
                with self.assertRaises(SystemExit) as exit_status:
                    runpy.run_module("check", run_name="__main__")
                self.assertNotEqual(exit_status.exception.code, 0)
                self.assertIn("3 BROKEN", output.getvalue())

    def test_reports_distinguish_old_and_new_counts(self):
        old = dict(cell="h1", server="pitu", disturbed=False, round=1, failed=4, rps=1,
                   core_us=1, p50=1, p99=1, p999=1, mem=1, core_busy=1, load_busy=1)
        new = dict(old, round=2, failed=1, sent=2, connection_errors={"read": 3, "write": 2})
        for script in ("report", "duel"):
            for rows in ([old], [new], [old, new]):
                with self.subTest(script=script, rows=len(rows)), tempfile.NamedTemporaryFile("w") as file:
                    file.writelines(json.dumps(row) + "\n" for row in rows)
                    file.flush()
                    result = subprocess.check_output([sys.executable, f"{run.HERE}/{script}.py", file.name], text=True)
                    self.assertIn(f"failed {sum(row['failed'] for row in rows)}", result)
                    self.assertEqual("connection_errors 5" in result, new in rows)
                    self.assertEqual("mixed" in result, len(rows) == 2)
