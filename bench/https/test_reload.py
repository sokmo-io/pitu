"""Run with python3 -m unittest discover -s bench/https -p test_reload.py."""
import json, signal, ssl, subprocess, tempfile, unittest
from pathlib import Path
from unittest.mock import Mock, call, patch

import check
import reload
import run

NAME = "change.example.com"
SERVERS = Path(__file__).resolve().parents[1] / "servers"


class Reload(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.state = Path(directory.name)
        (self.state / "certs").mkdir()
        for host in (NAME, "example.com"):
            cert = ssl.DER_cert_to_PEM_cert(host.encode())
            (self.state / "certs" / (host + ".crt")).write_text(cert)
        for name in ("httpd.pid", "cgroup.procs"):
            (self.state / name).write_text("123\n")
        for mock in (patch.multiple(run, STATE=directory.name,
                                   configuration=lambda name: (SERVERS / name).read_text()),
                     patch.multiple(reload, STATE=directory.name, group=lambda _: directory.name,
                                    sh=lambda _: subprocess.CompletedProcess([], 0)),
                     patch("os.kill")):
            mock.start()
            self.addCleanup(mock.stop)

    @patch.object(reload, "wait_for_site")
    def test_one_site_then_back_to_the_original(self, wait):
        for server, main, extra, declaration in [
            ("nginx-stream", "nginx-8443.conf", "extra-nginx*.conf", f"server_name {NAME};"),
            ("apache-log", "httpd.conf", "extra-httpd*.conf", f"ServerName {NAME}"),
            ("caddy", "Caddyfile", "extra-caddy*", f"https://{NAME}:8443"),
            ("pitu@hyper", "pitu-8443.toml", None, f'host = "{NAME}"'),
            ("pitu-main@hyper:pitu-http", "pitu-8443.toml", None, f'host = "{NAME}"'),
        ]:
            def config():
                text = (self.state / main).read_text()
                if extra:
                    self.assertIn(extra, text)
                    text += "".join(path.read_text() for path in sorted(self.state.glob(extra)))
                return text

            with self.subTest(server=server):
                run.command(server)
                original = config()
                wait.reset_mock()
                for number in range(10):
                    reload.reload(server, number)
                    text = config()
                    if number == 0:
                        added = text
                    self.assertEqual(text, original if number % 2 else added)
                kind = server.partition("-")[0] if extra else "pitu"
                self.assertEqual(wait.call_args_list, [call(kind, True), call(kind, False)] * 5)
                self.assertEqual(added.count(declaration), 1)
                self.assertIn(original, added)
                if extra:
                    self.assertIn(f"/certs/{NAME}.crt", added)
                    self.assertIn(f"/certs/{NAME}.key", added)
                    self.assertIn("127.0.0.1:8001", added[len(original):])
                else:
                    self.assertIn("port = 8001", added[len(original):])

    @patch.object(reload, "wait_for_site")
    def test_each_server_gets_its_own_signal(self, _):
        for server, number in [("apache-log", signal.SIGUSR1), ("pitu@hyper", signal.SIGHUP)]:
            with self.subTest(server=server), patch("os.kill") as kill:
                run.command(server)
                reload.reload(server, 0)
                kill.assert_called_once_with(123, number)
        for server, words in [("nginx", "nginx -s reload"), ("caddy", "caddy reload")]:
            for code in (0, 1):
                with self.subTest(server=server, code=code), \
                     patch.object(reload, "sh", return_value=subprocess.CompletedProcess([], code)) as command:
                    run.command(server)
                    if code:
                        self.assertRaises(subprocess.CalledProcessError, reload.reload, server, 0)
                    else:
                        reload.reload(server, 0)
                    self.assertIn(words, command.call_args.args[0])

    def test_a_signal_alone_is_no_proof(self):
        run.command("nginx")
        with patch("socket.create_connection", side_effect=TimeoutError), \
             patch("time.monotonic", side_effect=[0, 0, 2]), patch("time.sleep"), \
             self.assertRaises(RuntimeError):
            reload.reload("nginx", 0)

    def test_apache_may_take_a_second_to_notice_the_signal(self):
        now = [0.0]

        def sleep(seconds):
            now[0] += seconds

        def answer(_, name):
            return name.encode() if name == "example.com" or now[0] > 1.1 else b"example.com"

        with patch.object(reload, "answer", answer), \
             patch("time.monotonic", lambda: now[0]), patch("time.sleep", sleep):
            reload.wait_for_site("apache", True)
        self.assertLess(now[0], 1.9)

    def test_control_and_ten_reloads_during_load(self):
        for count in (0, 10):
            now = [0.0]
            times = []

            def sleep(seconds):
                now[0] += seconds

            def change(server, number):
                times.append((number, round(now[0], 1)))
                sleep(0.5)

            with self.subTest(count=count), patch.object(reload, "reload", change), \
                 patch.object(run, "start"), patch.object(run, "load", return_value={"core_steal": 0, "load_steal": 0}), \
                 patch("time.monotonic", lambda: now[0]), patch("time.sleep", sleep):
                row = reload.measure("nginx", "h1:1:100:1:2000", count)
                self.assertEqual(row["reloads"], count)
                self.assertEqual(times, [(i, round(2.5 + i * 1.9, 1)) for i in range(count)])

    def test_apache_must_distinguish_the_site_from_its_fallback(self):
        with patch.object(reload, "certificate", return_value=b"same"), \
             patch.object(reload, "answer", return_value=b"same"), self.assertRaises(RuntimeError):
            reload.wait_for_site("apache", True)

    def test_a_generic_tls_error_cannot_confirm_removal(self):
        with patch.object(reload, "answer", side_effect=["TLSV1_ALERT_INTERNAL_ERROR", b"example.com"]), \
             patch.object(reload, "caddy_sites", return_value=[NAME, "example.com"]), \
             patch("time.monotonic", side_effect=[0, 0, 2]), patch("time.sleep"), \
             self.assertRaises(RuntimeError):
            reload.wait_for_site("caddy", False)

    def test_waits_for_the_server_to_switch_and_checks_the_main_site(self):
        for kind, absent in [
            ("nginx", "TLSV1_UNRECOGNIZED_NAME"),
            ("pitu", "TLSV1_ALERT_ACCESS_DENIED"),
            ("apache", b"example.com"),
        ]:
            for present in (True, False):
                before, after = (absent, NAME.encode()) if present else (NAME.encode(), absent)
                answers = [before, "TLSV1_ALERT_INTERNAL_ERROR", after, b"wrong", after, b"example.com"]
                with self.subTest(kind=kind, present=present), \
                     patch.object(reload, "answer", side_effect=answers) as probe, \
                     patch("time.monotonic", return_value=0), patch("time.sleep"):
                    reload.wait_for_site(kind, present)
                    self.assertEqual([args[1] for args, _ in probe.call_args_list],
                                     [NAME, NAME, NAME, "example.com", NAME, "example.com"])

    def test_caddy_must_report_the_right_active_sites(self):
        for present in (True, False):
            for hosts in ([], ["example.com"], [NAME], ["example.com", NAME], ["example.com", NAME, NAME]):
                routes = [{"match": [{"host": [host]}]} for host in hosts]
                with self.subTest(present=present, hosts=hosts), \
                     patch("socket.socket"), patch.object(reload, "HTTPConnection") as admin, \
                     patch.object(reload, "answer", return_value=b"example.com"), \
                     patch("time.monotonic", side_effect=[0, 0, 2]), patch("time.sleep"):
                    response = admin.return_value.getresponse.return_value.__enter__.return_value
                    response.status = 200
                    response.read.return_value = json.dumps({"srv0": {"routes": routes}})
                    if hosts == (["example.com", NAME] if present else ["example.com"]):
                        reload.wait_for_site("caddy", present)
                    else:
                        with self.assertRaises(RuntimeError):
                            reload.wait_for_site("caddy", present)

    def test_check_refuses_a_run_when_the_reload_fails(self):
        done = Mock()
        done.wait.side_effect = [False, True]
        with patch.object(check, "threading", Event=lambda: done), \
             patch.object(check, "reload", side_effect=RuntimeError("stale")) as change, \
             patch.object(subprocess, "run"):
            with self.assertRaisesRegex(RuntimeError, "stale"):
                check.check("pitu", "client")
            change.assert_called_once_with("pitu", 0)
