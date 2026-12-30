"""The gzip comparison opts both servers in without changing the other runs."""
import tempfile, unittest
from pathlib import Path
from unittest.mock import patch

import compression, run

SERVERS = Path(__file__).resolve().parents[1] / "servers"


class Files(unittest.TestCase):
    def test_every_server_sends_the_files_itself(self):
        with tempfile.TemporaryDirectory() as state, patch.multiple(
            run, STATE=state, configuration=lambda name: (SERVERS / name).read_text()
        ):
            for server, file, has, lacks in [
                ("pitu-main", "pitu-8443.toml", "\npublic = ", "gzip_static"),
                ("nginx", "nginx-8443.conf", "gzip on;", "gzip_static"),
                ("nginx-prepared", "nginx-8443.conf", "gzip off; gzip_static on;", "proxy_pass"),
            ]:
                run.command(server.removesuffix("-prepared"), gzip=True)
                compression.serve_files(server)
                text = Path(state, file).read_text()
                self.assertIn(compression.FOLDER, text)
                self.assertIn(has, text)
                self.assertNotIn(lacks, text)


class Compression(unittest.TestCase):
    def test_only_the_comparison_uses_gzip(self):
        with tempfile.TemporaryDirectory() as state, patch.multiple(
            run, STATE=state, configuration=lambda name: (SERVERS / name).read_text()
        ):
            for server, file, enabled, disabled in [
                ("pitu-main", "pitu-8443.toml", "response.compress = true", "response.compress = false"),
                ("nginx", "nginx-8443.conf", "gzip on; gzip_comp_level 4;", "gzip off;"),
            ]:
                path = Path(state, file)
                run.command(server, gzip=True)
                self.assertIn(enabled, path.read_text())
                self.assertNotIn(disabled, path.read_text())
                run.command(server)
                self.assertNotIn(enabled, path.read_text())
                self.assertIn(disabled, path.read_text())
