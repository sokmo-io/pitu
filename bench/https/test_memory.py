"""Run with python3 -m unittest discover -s bench/https."""
import io, unittest
from contextlib import redirect_stdout
from unittest.mock import patch

import memory, run


class Memory(unittest.TestCase):
    def test_steady(self):
        for expected, name, seen in [
            (False, "nothing yet", []),
            (False, "too short to say", [50] * 30),
            (True, "the same for 30 seconds", [50] * 31),
            (True, "growth that ended", list(range(10, 51)) + [50] * 30),
            (False, "growth that just ended", list(range(10, 50)) + [50] * 20),
            (False, "slow growth", [50 + second / 10 for second in range(60)]),
            (False, "one step at the end", [50] * 59 + [51]),
            (True, "a step below 2%", [50] * 59 + [50.9]),
            (True, "up and down", [40, 50] * 30),
            (True, "memory that went back", [90] + [50] * 30),
        ]:
            with self.subTest(name):
                self.assertEqual(memory.steady(seen), expected)

    def test_summary(self):
        now = {"pss": 10, "dirty": 5, "sockets": 1, "processes": 1}
        row = {"case": "slow:h2:1024@40:100", "server": "nginx", "before": now, "after": now,
               "during": dict(now, pss=12, sockets=4), "usual": {"pss": 11, "sockets": 2}, "closed": 0, "seconds": 180, "disturbed": False}
        for steady in (True, False):
            with self.subTest(steady=steady), redirect_stdout(io.StringIO()) as output:
                memory.show(dict(row, steady=steady))
                self.assertIn("2.0 KiB for each connection and 3.0 in sockets", output.getvalue())
                self.assertIn("usually 11.0 and 2.0", output.getvalue())
                self.assertEqual("NOT STEADY after 180 s" in output.getvalue(), not steady)


class Line(unittest.TestCase):
    def test_only_a_cell_with_a_line_leaves_the_loopback_device(self):
        with patch.object(run, "sh") as sh:
            sh.return_value.returncode, sh.return_value.stdout = 0, "{}"
            run.load("h2:100:8:4:500", 1, 2)
            plain = sh.call_args[0][0]
            run.load("h2:100:8:4:500@40:100", 1, 2)
            slow = sh.call_args[0][0]
        self.assertNotIn("nsenter", plain)
        self.assertIn("nsenter", slow)
        for command in (plain, slow):
            self.assertIn("proto=h2 size=100 c=8 m=4 rate=500 warm=1 for=2", command)


if __name__ == "__main__":
    unittest.main()
