#!/usr/bin/env python3
"""Compare the release Rust controller with the original Python controller.

Uses isolated runtime/config directories. Live Niri is queried read-only; mode
switches run only against the fake Niri from the integration tests.
"""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import platform
import statistics
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
BINARY = ROOT / "target/release/niri-display-modes"
BASELINE = "4be469d:niri-display-modes/controller.py"
PYTHON = "/usr/bin/python3"


def run(argv, env=None, check=True):
    return subprocess.run(argv, cwd=ROOT, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          text=True, timeout=30, check=check)


def summary(samples):
    data = sorted(samples)
    index = max(0, (95 * len(data) + 99) // 100 - 1)
    return {"n": len(data), "median_ms": round(statistics.median(data), 2),
            "p95_ms": round(data[index], 2)}


def measure(command, env, expected=0):
    before = time.perf_counter_ns()
    result = run(command, env, check=False)
    elapsed = (time.perf_counter_ns() - before) / 1_000_000
    if result.returncode != expected:
        raise RuntimeError(f"{command}: exit {result.returncode}: {result.stdout} {result.stderr}")
    return elapsed


def alternating(commands, envs, count, args=(), expected=0):
    results = {name: [] for name in commands}
    names = list(commands)
    # Alternate order so temperature and system load affect both implementations.
    for index in range(count):
        for name in names if index % 2 == 0 else reversed(names):
            results[name].append(measure([*commands[name], *args], envs[name], expected))
    return {name: summary(samples) for name, samples in results.items()}


def proc_ticks(pid):
    # Linux /proc fields after the parenthesized command start at field 3.
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1].split()
    return sum(int(fields[index]) for index in (11, 12, 13, 14))


def rss_kib(pid):
    for line in Path(f"/proc/{pid}/status").read_text().splitlines():
        if line.startswith("VmRSS:"):
            return int(line.split()[1])
    raise RuntimeError(f"RSS missing for {pid}")


class Daemons:
    def __init__(self, commands, envs):
        self.commands, self.envs = commands, envs
        self.procs = {}

    def __enter__(self):
        try:
            for name, command in self.commands.items():
                proc = subprocess.Popen([*command, "serve"], env=self.envs[name],
                                        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
                self.procs[name] = proc
                path = Path(self.envs[name]["XDG_RUNTIME_DIR"]) / "niri-display-modes/control.sock"
                deadline = time.monotonic() + 10
                while not path.exists():
                    if proc.poll() is not None:
                        raise RuntimeError(f"{name} daemon failed: {proc.stderr.read()}")
                    if time.monotonic() > deadline:
                        raise RuntimeError(f"{name} daemon failed to start")
                    time.sleep(0.01)
            return self
        except Exception:
            self.__exit__(None, None, None)
            raise

    def __exit__(self, *_):
        for proc in self.procs.values():
            if proc.poll() is None:
                proc.terminate()
        for proc in self.procs.values():
            try:
                proc.communicate(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.communicate()


def environment(root, name, fake=False):
    path = root / name
    (path / "runtime").mkdir(parents=True)
    (path / "config").mkdir()
    result = {**os.environ, "XDG_RUNTIME_DIR": str(path / "runtime"), "XDG_CONFIG_HOME": str(path / "config")}
    if fake:
        spec = importlib.util.spec_from_file_location("integration", ROOT / "tests/test_integration.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        bindir = path / "bin"
        bindir.mkdir()
        for name, content in (("niri", module.FAKE_NIRI), ("notify-send", "#!/bin/sh\nexit 0\n")):
            program = bindir / name
            program.write_text(content)
            program.chmod(0o755)
        state = path / "outputs.json"
        state.write_text(json.dumps({"eDP-1": module.screen("eDP-1", 0, 1080),
                                     "HDMI-A-2": module.screen("HDMI-A-2", 0, 0)}))
        result.update(PATH=str(bindir) + os.pathsep + result["PATH"], FAKE_OUTPUTS=str(state),
                      FAKE_MIRROR_PID=str(path / "mirror.pid"))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--samples", type=int, default=30)
    parser.add_argument("--switch-samples", type=int, default=12)
    parser.add_argument("--idle-seconds", type=float, default=12)
    args = parser.parse_args()
    if args.samples < 2 or args.switch_samples < 2 or args.idle_seconds <= 0:
        parser.error("samples must be at least 2 and idle seconds must be positive")
    if not BINARY.exists():
        parser.error("build the Rust release binary first: cargo build --release --locked")
    if not os.environ.get("NIRI_SOCKET"):
        parser.error("NIRI_SOCKET is required for the read-only live Niri benchmark")
    baseline = run(["git", "show", BASELINE]).stdout
    with tempfile.TemporaryDirectory(prefix="niri-modes-benchmark-") as temp:
        root = Path(temp)
        reference = root / "controller.py"
        reference.write_text(baseline)
        commands = {"python": [PYTHON, str(reference)], "rust": [str(BINARY)]}
        live_envs = {name: environment(root, name + "-live") for name in commands}
        launch = alternating(commands, live_envs, args.samples, expected=2)
        with Daemons(commands, live_envs) as daemons:
            # Warm up both controllers and the compositor before measurement.
            alternating(commands, live_envs, 2, args=("status",))
            status = alternating(commands, live_envs, args.samples, args=("status",))
            rss = {name: rss_kib(proc.pid) for name, proc in daemons.procs.items()}
            before = {name: proc_ticks(proc.pid) for name, proc in daemons.procs.items()}
            start = time.monotonic()
            time.sleep(args.idle_seconds)
            elapsed = time.monotonic() - start
            hz = os.sysconf("SC_CLK_TCK")
            idle_cpu = {name: round(100 * (proc_ticks(proc.pid) - before[name]) / hz / elapsed, 2)
                        for name, proc in daemons.procs.items()}
        fake_envs = {name: environment(root, name + "-fake", fake=True) for name in commands}
        with Daemons(commands, fake_envs):
            alternating(commands, fake_envs, 2, args=("select", "extend", "HDMI-A-2"))
            switch = alternating(commands, fake_envs, args.switch_samples,
                                 args=("select", "extend", "HDMI-A-2"))
        results = {
            "machine": platform.platform(),
            "python": run([PYTHON, "--version"]).stdout.strip(),
            "rustc": run(["rustc", "--version"]).stdout.strip(),
            "niri": run(["niri", "--version"]).stdout.strip(),
            "baseline_commit": BASELINE,
            "rust_binary_bytes": BINARY.stat().st_size,
            "python_controller_bytes": len(baseline.encode()),
            "cli_launch_no_daemon": launch,
            "live_niri_status": status,
            "simulated_extend": switch,
            "daemon_rss_kib": rss,
            "idle_cpu_pct_including_waited_children": idle_cpu,
            "idle_seconds": round(elapsed, 2),
        }
        print(json.dumps(results, indent=2))


if __name__ == "__main__":
    main()
