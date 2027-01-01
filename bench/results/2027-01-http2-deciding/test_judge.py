"""python3 -m unittest test_judge.py: clear, close and missing data for judge.py."""
import json, os, random, statistics, tempfile, unittest

import judge


def around(middle, width, count):
    """Values spread evenly from middle - width to middle + width, in a mixed order."""
    values = [middle + width * (2 * i / (count - 1) - 1) for i in range(count)]
    return [values[i * 7 % count] for i in range(count)] if count % 7 else values


class Results:
    """Writes the files of full.sh. change(server, case, round, row) can spoil a row of pitu-http."""

    def __init__(self, root, change=lambda *words: None):
        self.root, self.change = root, change
        for server in ("ubuntu-24.04", "ubuntu-26.04"):
            self.step(server, "check.txt", ["checked", "DONE"])
            for case, count in judge.DUELS.items():
                kind = "line" if "@" in case else "full"
                if count == 120:
                    kind = "mix" if case == judge.MIX else "rate"
                    self.step(server, f"{kind}/1_{case}.jsonl", self.rows(server, case, range(1, 41), "cell"))
                    self.step(server, f"{kind}/2_{case}.jsonl", self.rows(server, case, range(1, 81), "cell"))
                    continue
                self.step(server, f"{kind}/{case}.jsonl", self.rows(server, case, range(1, count + 1), "cell"))
            for number in range(1, 21):
                lines = [row for case in judge.RELOADS for row in self.rows(server, case, [number], "cell")]
                self.step(server, f"reload/{number}.jsonl", lines)
            for number in range(1, 7):
                for case in judge.MEMORY:
                    self.step(server, f"memory/{number}_{case}.jsonl", self.rows(server, case, [number], "case"))
        for case, count in judge.SMALL.items():
            self.step("small", f"small/{case}.jsonl", self.rows("small", case, range(1, count + 1), "cell"))
        for case, count in judge.USUAL.items():
            self.step("small", f"usual/{case}.jsonl", self.rows("usual", case, range(1, count + 1), "cell"))

    def rows(self, server, case, rounds, key):
        for number in rounds:
            for engine in ("hyper", "pitu-http"):
                own = engine == "pitu-http"
                memory = 7 if own else 10
                row = {"server": f"pitu-x:{engine}", key: case, "round": number, "disturbed": False, "failed": 0, "reloads": 10,
                       "rps": 1010 if own else 1000, "p99": 990 if own else 1000, "mem": memory,
                       "load": {"rps": 1000, "failed": 0},
                       "heavy": {"rps": 100, "p99": 100, "failed": 0},
                       "peak": {"processes": memory, "sockets": 5, "sum": memory + 5, "application_sockets": 1}}
                if own:
                    self.change(server, case, number, row)
                yield json.dumps(row)

    def step(self, server, name, lines, status=0):
        path = os.path.join(self.root, server, name)
        done = os.path.join(self.root, server, "done", name.replace("/", "-"))
        for file, text in ((path, "\n".join(lines) + "\n"), (done, f"{status}\n")):
            os.makedirs(os.path.dirname(file), exist_ok=True)
            with open(file, "w") as out:
                out.write(text)


class Words(unittest.TestCase):
    def test_the_limits_themselves(self):
        self.assertEqual(judge.word("requests", 97, 97, 99), judge.MET)
        self.assertEqual(judge.word("requests", 96.9, 90, 110), judge.MISSED)
        self.assertEqual(judge.word("requests of the uploads", 100, 96.9, 103), judge.OPEN)
        for limit in ("p99", "memory", "with sockets"):
            self.assertEqual(judge.word(limit, 105, 90, 105), judge.MET)
            self.assertEqual(judge.word(limit, 105, 90, 105.1), judge.OPEN)
            self.assertEqual(judge.word(limit, 105.1, 90, 106), judge.MISSED)

    def test_the_main_case_needs_one_of_two(self):
        self.assertEqual(judge.gain((100, 98, 102), (60, 59, 61)), judge.MET)
        self.assertEqual(judge.gain((112, 110, 114), (100, 99, 101)), judge.MET)
        self.assertEqual(judge.gain((112, 108, 114), (100, 99, 101)), judge.OPEN)
        self.assertEqual(judge.gain((109, 108, 114), (81, 79, 90)), judge.MISSED)

    def test_the_range_is_that_of_rfc_0003(self):
        middle, low, high = judge.interval(around(100, 10, 40))
        self.assertAlmostEqual(middle, 100)
        self.assertTrue(90 < low < 100 < high < 110)
        # The slow way of the run of 24 December 2026, which RFC 0003 names.
        for values in (around(100, 10, 40), [120 if n in (1, 9, 16, 17) else 100 + n / 10 for n in range(1, 21)]):
            chance = random.Random(1)
            medians = sorted(statistics.median(chance.choices(values, k=len(values))) for _ in range(2000))
            for found, expected in zip(judge.interval(values), (statistics.median(values), medians[50], medians[1949])):
                self.assertAlmostEqual(found, expected)


class Outcome(unittest.TestCase):
    def result(self, change=lambda *words: None, after=lambda results: None, servers=judge.SERVERS):
        with tempfile.TemporaryDirectory() as root:
            after(Results(root, change))
            return judge.judge({server: os.path.join(root, server) for server in servers})

    def spoil(self, server, case, key, values):
        def change(this_server, this_case, number, row):
            if (this_server, this_case) == (server, case):
                row[key] = values[number - 1]
        return change

    def test_clear_data_lets_the_default_change(self):
        result = self.result()
        self.assertEqual({word for word, _ in result.words}, {judge.MET})
        self.assertEqual(result.outcome(), "THE DEFAULT MAY CHANGE")

    def test_one_missed_case_on_one_server_is_enough(self):
        for server, case, rounds in (("ubuntu-26.04", "h2:1up100:8:8", 40), ("small", "h2:100:1000:1", 20)):
            result = self.result(self.spoil(server, case, "p99", around(1060, 5, rounds)))
            self.assertEqual([word for word, _ in result.words].count(judge.MISSED), 1)
            self.assertTrue(result.outcome().startswith("HYPER STAYS"))

    def test_the_usual_limit_of_tcp_is_shown_and_decides_nothing(self):
        result = self.result(self.spoil("usual", "h2:100:1000:1", "p99", around(1300, 5, 12)))
        self.assertEqual(result.outcome(), "THE DEFAULT MAY CHANGE")
        lost = [line for line in result.lines if judge.MISSED in line]
        self.assertEqual(len(lost), 1)
        self.assertIn("usual limit of TCP, decides nothing", lost[0])

    def test_a_usual_step_that_failed_or_is_missing_decides_nothing(self):
        case = "h2:100:1000:1"
        for after in (lambda results: results.step("small", f"usual/{case}.jsonl", [], 1),
                      lambda results: open(f"{results.root}/small/done/usual-{case}.jsonl", "w").close(),
                      lambda results: os.unlink(f"{results.root}/small/done/usual-{case}.jsonl")):
            result = self.result(after=after)
            self.assertEqual(result.outcome(), "THE DEFAULT MAY CHANGE")
            self.assertTrue(any("0 of 12 pairs" in line and "decides nothing" in line for line in result.lines))

    def test_a_close_case_is_named_and_does_not_stop(self):
        result = self.result(self.spoil("ubuntu-24.04", "h2:1:8:8", "p99", around(1030, 100, 40)))
        self.assertIn((judge.OPEN, False), result.words)
        self.assertEqual(result.outcome(), "THE DEFAULT MAY CHANGE")

    def test_a_range_that_is_too_wide_decides_nothing(self):
        result = self.result(self.spoil("ubuntu-24.04", "h2:1:8:8", "p99", around(1030, 600, 40)))
        self.assertIn((judge.OPEN, True), result.words)
        self.assertIn("too wide", result.outcome())

    def test_a_failed_request_misses(self):
        result = self.result(self.spoil("ubuntu-24.04", "h1:1:100:1:2000", "failed", [0] * 19 + [1]))
        self.assertTrue(result.outcome().startswith("HYPER STAYS"))

    def test_p99_beside_a_reload_is_shown_and_decides_nothing(self):
        case = "h1:1:100:1:2000"
        result = self.result(self.spoil("ubuntu-24.04", case, "p99", around(2000, 5, 20)))
        self.assertEqual(result.outcome(), "THE DEFAULT MAY CHANGE")
        self.assertRegex("\n".join(result.lines), f"{case} +p99 +shown only +200")
        result = self.result(self.spoil("ubuntu-24.04", case, "rps", around(900, 5, 20)))
        self.assertTrue(result.outcome().startswith("HYPER STAYS"))

    def test_a_connection_that_closed_misses_also_when_no_request_failed(self):
        for case, key, value in (("h1:1:100:1:2000", "reopened", 1), ("idle:h1:1000", "closed", 1),
                                 ("h2:1:8:8", "connection_errors", {"handshake: timeout": 2}), (judge.MIX, "heavy", {"rps": 100, "p99": 100, "reopened": 1})):
            def change(server, this_case, number, row):
                if this_case == case and number == 1:
                    row[key] = value
            self.assertTrue(self.result(change).outcome().startswith("HYPER STAYS"), case)

    def test_a_connection_counts_once_when_it_ended_with_an_error(self):
        broken = {"load": {"rps": 1000, "reopened": 1, "connection_errors": {"read: reset by peer": 1}}}
        self.assertEqual(judge.closed(broken), 1)
        self.assertEqual(judge.closed({"load": {"rps": 1000, "reopened": 2}}), 2)

    def test_a_row_without_the_load_that_its_case_needs_does_not_count(self):
        for case, key in (("full:h2:1:1000:1", "load"), (judge.MIX, "heavy")):
            def change(server, this_case, number, row):
                if this_case == case:
                    row[key] = None
                    if case != judge.MIX:
                        del row["rps"]
            self.assertIn("missing", self.result(change).outcome(), case)

    def test_memory_of_a_server_that_answered_nobody_does_not_count(self):
        result = self.result(self.spoil("ubuntu-24.04", "full:h2:1:1000:1", "load", [{"rps": 0, "failed": 0}] * 6))
        self.assertIn("missing", result.outcome())

    def test_a_round_that_is_there_twice_decides_nothing(self):
        def copy(results):
            results.step("ubuntu-24.04", "full/copy.jsonl", results.rows("ubuntu-24.04", "h2:1:8:8", range(1, 11), "cell"))
        self.assertIn("missing", self.result(after=copy).outcome())

    def test_a_reload_that_is_there_twice_decides_nothing(self):
        case = "h2:1:10:10:2000"
        def copy(results):
            row = next(results.rows("ubuntu-24.04", case, [1], "cell"))
            with open(os.path.join(results.root, "ubuntu-24.04/reload/1.jsonl"), "a") as file:
                file.write(row + "\n")
        self.assertIn("missing", self.result(after=copy).outcome())

    def test_a_step_that_was_cut_off_while_it_ended_has_no_result(self):
        def empty(results):
            open(os.path.join(results.root, "ubuntu-24.04/done/full-h2:1:8:8.jsonl"), "w").close()
        self.assertIn("missing", self.result(after=empty).outcome())

    def test_exactly_on_a_limit_is_met(self):
        self.assertEqual(judge.percent(9.66, 9.2), 105)

    def test_a_little_beside_a_limit_is_missed(self):
        pairs = [(19432, 20033)] * 20 + [(19465, 20067)] * 20
        self.assertEqual(judge.word("requests", *judge.interval([judge.percent(*pair) for pair in pairs])), judge.MISSED)

    def test_disturbed_pairs_are_left_out_until_too_few_are_left(self):
        for bad, enough in ((10, True), (11, False)):
            marks = [True] * bad + [False] * (40 - bad)
            result = self.result(self.spoil("ubuntu-24.04", "h2:1:8:8", "disturbed", marks))
            self.assertEqual(result.outcome() == "THE DEFAULT MAY CHANGE", enough)

    def test_both_parts_of_a_fixed_rate_count(self):
        case = "h2:1:1000:1:4000"
        text = "\n".join(self.result().lines)
        self.assertRegex(text, f"{case} +p99 .*pairs 120")
        without = lambda results: os.remove(os.path.join(results.root, f"ubuntu-24.04/rate/2_{case}.jsonl"))
        self.assertIn("missing", self.result(after=without).outcome())

    def test_memory_that_never_was_steady_is_no_result(self):
        result = self.result(self.spoil("ubuntu-24.04", "slow:h2:200", "steady", [False] * 2 + [True] * 4))
        self.assertIn("missing", result.outcome())

    def test_a_missing_server_a_missing_file_and_a_failed_step(self):
        self.assertIn("missing", self.result(servers=judge.SERVERS[:2]).outcome())
        for after in (
            lambda results: os.remove(os.path.join(results.root, "small/small/h2:1:1000:1.jsonl")),
            lambda results: results.step("ubuntu-24.04", "memory/3_sites:400.jsonl", [], 1),
        ):
            self.assertIn("missing", self.result(after=after).outcome())

    def test_a_wrong_byte_misses(self):
        after = lambda results: results.step("ubuntu-24.04", "check.txt", ["checked", "3 BROKEN"], 1)
        self.assertTrue(self.result(after=after).outcome().startswith("HYPER STAYS"))

    def test_a_check_that_did_not_end_well_is_not_met(self):
        killed = lambda results: results.step("ubuntu-24.04", "check.txt", ["checked", "DONE"], 137)
        self.assertTrue(self.result(after=killed).outcome().startswith("HYPER STAYS"))
        no_mark = lambda results: os.remove(os.path.join(results.root, "ubuntu-24.04/done/check.txt"))
        self.assertIn("missing", self.result(after=no_mark).outcome())


if __name__ == "__main__":
    unittest.main()
