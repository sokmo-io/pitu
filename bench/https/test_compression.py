"""The gzip comparison opts both servers in without changing the other runs."""
import tempfile, unittest
from pathlib import Path
from unittest.mock import patch

import run

SERVERS = Path(__file__).resolve().parents[1] / "servers"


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
