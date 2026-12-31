"""Run Http11Probe against Pitu or the pitu-http example."""

import argparse
import json
import subprocess
import sys
import tomllib
from pathlib import Path
from tempfile import TemporaryDirectory

import common


def read_known(path):
    known = {engine: {} for engine in (*common.ENGINES, "bare")}
    add_known(path, known)
    add_known(path.with_name("http11probe-bare.toml"), {"bare": known["bare"]})
    return known


def add_known(path, known):
    entries = tomllib.loads(path.read_text(encoding="utf-8"))["known"]
    for entry in entries:
        for group in entry["group"]:
            if not group["reason"].strip() or not group["ids"] or not entry["engines"]:
                raise ValueError(f"empty group in {path}")
            for engine in entry["engines"]:
                if engine not in known:
                    raise ValueError(f"unknown target {engine} in {path}")
                for case in group["ids"]:
                    if case in known[engine]:
                        raise ValueError(f"duplicate {case} for {engine} in {path}")
                    known[engine][case] = entry["verdict"]


def check_report(path, known):
    results = json.loads(path.read_bytes())["results"]
    if not isinstance(results, list) or len(results) != 261:
        raise ValueError("expected 261 results")

    seen = set()
    differences = []
    for result in results:
        case = result["id"]
        if not isinstance(case, str) or not case.strip():
            raise ValueError("missing test id")
        if case in seen:
            raise ValueError(f"duplicate test id {case}")
        seen.add(case)
        expected = known.get(case, "Pass")
        verdict = result["verdict"]
        if verdict != expected:
            differences.append(f"{case} got {verdict}, expected {expected}")
    for case in sorted(known.keys() - seen):
        differences.append(f"{case} is missing")
    if differences:
        raise ValueError("\n".join(differences))


def run(program, dll, engine, app_port, known):
    with TemporaryDirectory() as directory:
        report = Path(directory, "report.json")
        if engine == "bare":
            server = common.server([program, "http1"], Path(directory, "bare.log"))
            host = common.LOOPBACK
        else:
            host = "localhost"
            config = Path(directory, "pitu.toml")
            config.write_text(f"""\
[server]
visitor_engine = "{engine}"

[[sites]]
host = "localhost"
port = {app_port}
""")
            server = common.pitu(program, config, "--listen", common.FREE_PORT)
        with server as port:
            subprocess.run(
                ["dotnet", dll, "--host", host, "--port", str(port), "--output", report],
                timeout=200, check=True,
            )
        check_report(report, known)


def main(program, dll, bare=False):
    known = read_known(Path(__file__).with_suffix(".toml"))
    failed = False
    with common.targets(bare) as (engines, app_port):
        for engine in engines:
            print(f"Running Http11Probe with {engine}", flush=True)
            try:
                run(program, dll, engine, app_port, known[engine])
            except (OSError, subprocess.SubprocessError, RuntimeError, ValueError, KeyError, TypeError) as error:
                print(f"{engine}: {error}", file=sys.stderr)
                failed = True
    return int(failed)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bare", action="store_true", help="run the pitu-http example alone")
    parser.add_argument("program")
    parser.add_argument("dll", help="published Http11Probe.Cli.dll")
    args = parser.parse_args()
    sys.exit(main(args.program, args.dll, args.bare))
