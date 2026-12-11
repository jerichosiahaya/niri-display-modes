"""End-to-end tests against fake Niri/Wayland commands, never the live session."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import unittest

ROOT = Path(__file__).parents[1]
BINARY = Path(os.environ.get("NIRI_MODES_BIN", ROOT / "target/release/niri-display-modes"))

FAKE_NIRI = '''#!/usr/bin/python3
import json, os, pathlib, sys
path = pathlib.Path(os.environ["FAKE_OUTPUTS"])
root = path.parent
args = sys.argv[1:]
outputs = json.loads(path.read_text())
if args == ["msg", "--json", "outputs"]:
    print(json.dumps(outputs))
elif args == ["msg", "--json", "windows"]:
    pidfile = pathlib.Path(os.environ["FAKE_MIRROR_PID"])
    if (root / "bad-windows").exists():
        print("invalid JSON")
    else:
        print(json.dumps([{"pid": int(pidfile.read_text()), "workspace_id": 2}] if pidfile.exists() else []))
elif args == ["msg", "--json", "workspaces"]:
    print(json.dumps([{"id": 2, "output": "HDMI-A-2"}]))
elif args[:2] == ["msg", "output"]:
    name, action = args[2:4]
    with (root / "actions").open("a") as f: f.write(json.dumps(args[2:]) + "\\n")
    if action == "on" and (root / "fail-on").exists():
        print("fake display failed", file=sys.stderr); sys.exit(1)
    if action == "on" and outputs[name]["logical"] is None:
        outputs[name]["logical"] = {"x": 0, "y": 0}
    elif action == "off" and not (root / "refuse-off").exists():
        outputs[name]["logical"] = None
    elif action == "position":
        if args[4] == "auto":
            outputs[name]["logical"] = {"x": 1920, "y": 0}
        else:
            outputs[name]["logical"] = {"x": int(args[5]), "y": int(args[6])}
    tmp = path.with_suffix(".tmp"); tmp.write_text(json.dumps(outputs)); tmp.replace(path)
else:
    sys.exit(2)
'''

FAKE_MIRROR = '''#!/usr/bin/python3
import os, pathlib, signal, time
p = pathlib.Path(os.environ["FAKE_MIRROR_PID"])
p.write_text(str(os.getpid()))
def stop(*_):
    p.unlink(missing_ok=True)
    raise SystemExit(0)
signal.signal(signal.SIGTERM, stop)
while True: time.sleep(0.1)
'''

FAKE_NOCTALIA = '''#!/usr/bin/python3
import json, os, pathlib, sys
sys.stdin.read()
path = pathlib.Path(os.environ["FAKE_MENU_QUEUE"])
choices = json.loads(path.read_text())
if choices:
    choice = choices.pop(0); path.write_text(json.dumps(choices))
    if choice is not None: print(choice)
'''


def screen(name, x, y, serial=None):
    return {"name": name, "make": "Example", "model": name, "serial": serial, "logical": {"x": x, "y": y}}


class IntegrationTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        bindir = self.root / "bin"
        bindir.mkdir()
        for name, code in (("niri", FAKE_NIRI), ("wl-mirror", FAKE_MIRROR),
                           ("noctalia", FAKE_NOCTALIA), ("notify-send", "#!/bin/sh\nexit 0\n")):
            target = bindir / name
            target.write_text(code)
            target.chmod(0o755)
        self.state = self.root / "outputs.json"
        self.write_state({"eDP-1": screen("eDP-1", 0, 1080), "HDMI-A-2": screen("HDMI-A-2", 0, 0)})
        self.env = {**os.environ, "PATH": str(bindir) + os.pathsep + os.environ["PATH"],
                    "XDG_RUNTIME_DIR": str(self.root / "runtime"), "XDG_CONFIG_HOME": str(self.root / "config"),
                    "FAKE_OUTPUTS": str(self.state), "FAKE_MIRROR_PID": str(self.root / "mirror.pid"),
                    "FAKE_MENU_QUEUE": str(self.root / "queue.json")}
        self.proc = None
        self.addCleanup(self.stop)
        self.start()

    def write_state(self, value):
        tmp = self.state.with_suffix(".new")
        tmp.write_text(json.dumps(value))
        tmp.replace(self.state)

    def start(self):
        self.proc = subprocess.Popen([str(BINARY), "serve"], env=self.env,
                                     stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
        self.wait(lambda: (self.root / "runtime/niri-display-modes/control.sock").exists())

    def stop(self):
        if self.proc is not None:
            if self.proc.poll() is None:
                self.proc.terminate()
            self.proc.communicate(timeout=10)
            self.proc = None

    def wait(self, predicate):
        for _ in range(120):
            if predicate(): return
            if self.proc is not None and self.proc.poll() is not None:
                self.fail("controller exited: " + self.proc.stderr.read())
            time.sleep(0.1)
        self.fail("timed out waiting for controller")

    def command(self, *args, expected=0):
        result = subprocess.run([str(BINARY), *args], env=self.env, capture_output=True, text=True, timeout=20)
        self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
        return json.loads(result.stdout) if result.stdout.strip() else None

    def config(self):
        return self.root / "config/niri-display-modes/config.json"

    def test_existing_python_preference_restores_on_start(self):
        self.stop()
        self.config().parent.mkdir(parents=True)
        self.config().write_text(json.dumps({
            "mode": "external", "external": {"connector": "HDMI-A-2", "make": "Example", "model": "HDMI-A-2", "serial": None},
            "layout": {"eDP-1": {"x": 0, "y": 1080}, "HDMI-A-2": {"x": 0, "y": 0}},
        }))
        self.start()
        self.wait(lambda: json.loads(self.state.read_text())["eDP-1"]["logical"] is None)
        self.assertEqual(self.command("status")["mode"], "external")

    def test_second_daemon_cannot_replace_the_first_socket(self):
        result = subprocess.run([str(BINARY), "serve"], env=self.env, capture_output=True, text=True, timeout=10)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Another display controller", result.stderr)
        self.assertTrue(self.command("status")["ok"])

    def test_duplicate_then_disconnect_and_restore_external_only(self):
        reply = self.command("select", "duplicate", "HDMI-A-2")
        self.assertEqual(reply["mode"], "duplicate")
        self.assertTrue((self.root / "mirror.pid").exists())
        reply = self.command("select", "external", "HDMI-A-2")
        self.assertEqual(reply["mode"], "external")
        self.assertFalse((self.root / "mirror.pid").exists())
        current = json.loads(self.state.read_text())
        external = current.pop("HDMI-A-2")
        self.write_state(current)
        self.wait(lambda: json.loads(self.state.read_text())["eDP-1"]["logical"] is not None)
        current = json.loads(self.state.read_text())
        current["HDMI-A-2"] = external
        self.write_state(current)
        self.wait(lambda: json.loads(self.state.read_text())["eDP-1"]["logical"] is None)
        self.assertEqual(self.command("status")["mode"], "external")
        self.assertEqual(json.loads(self.config().read_text())["mode"], "external")

    def test_mirror_is_terminated_if_controller_is_killed(self):
        self.command("select", "duplicate", "HDMI-A-2")
        # Give the fake mirror time to install its SIGTERM handler.
        time.sleep(0.2)
        self.proc.kill()
        self.proc.communicate(timeout=10)
        self.proc = None
        self.wait(lambda: not (self.root / "mirror.pid").exists())

    def test_saved_duplicate_restores_after_restart_and_kills_child_on_exit(self):
        self.command("select", "duplicate", "HDMI-A-2")
        self.stop()
        self.assertFalse((self.root / "mirror.pid").exists())
        self.start()
        self.wait(lambda: (self.root / "mirror.pid").exists())
        self.assertEqual(self.command("status")["mode"], "duplicate")

    def test_extend_auto_positions_a_previously_disabled_target(self):
        self.stop()
        state = json.loads(self.state.read_text())
        state["HDMI-A-2"]["logical"] = None
        self.write_state(state)
        self.config().parent.mkdir(parents=True)
        self.config().write_text(json.dumps({
            "mode": "internal",
            "external": {"connector": "HDMI-A-2", "make": "Example",
                          "model": "HDMI-A-2", "serial": None},
            "layout": {"eDP-1": {"x": 0, "y": 1080}},
        }))
        self.start()

        self.command("select", "extend", "HDMI-A-2")
        current = json.loads(self.state.read_text())
        self.assertEqual(current["HDMI-A-2"]["logical"], {"x": 1920, "y": 0},
                         (self.root / "actions").read_text())
        self.assertEqual(json.loads(self.config().read_text())["layout"]["HDMI-A-2"],
                         {"x": 1920, "y": 0})

    def test_external_mode_enables_target_before_disabling_laptop(self):
        self.command("select", "external", "HDMI-A-2")
        actions = [json.loads(line) for line in (self.root / "actions").read_text().splitlines()]
        self.assertLess(actions.index(["HDMI-A-2", "on"]), actions.index(["eDP-1", "off"]))
        self.assertEqual(json.loads(self.config().read_text())["layout"]["eDP-1"], {"x": 0, "y": 1080})

    def test_enable_failure_does_not_disable_or_save(self):
        (self.root / "fail-on").touch()
        reply = self.command("select", "external", "HDMI-A-2", expected=1)
        self.assertIn("fake display failed", reply["error"])
        self.assertIsNotNone(json.loads(self.state.read_text())["eDP-1"]["logical"])
        self.assertFalse(self.config().exists())

    def test_refused_off_is_not_saved(self):
        (self.root / "refuse-off").touch()
        reply = self.command("select", "internal", "HDMI-A-2", expected=1)
        self.assertIn("did not turn off", reply["error"])
        self.assertFalse(self.config().exists())

    def test_bad_mirror_window_query_cleans_up_and_does_not_save(self):
        (self.root / "bad-windows").touch()
        reply = self.command("select", "duplicate", "HDMI-A-2", expected=1)
        self.assertIn("invalid JSON", reply["error"])
        self.assertFalse((self.root / "mirror.pid").exists())
        self.assertFalse(self.config().exists())

    def test_invalid_target_never_changes_outputs(self):
        self.command("select", "external", "eDP-1", expected=1)
        self.assertFalse((self.root / "actions").exists())
        self.assertFalse(self.config().exists())

    def test_recovery_without_daemon_does_not_erase_preference(self):
        self.command("select", "external", "HDMI-A-2")
        self.stop()
        self.assertTrue(self.command("recover")["ok"])
        self.assertIsNotNone(json.loads(self.state.read_text())["eDP-1"]["logical"])
        self.assertEqual(json.loads(self.config().read_text())["mode"], "external")

    def test_external_change_invalidates_reported_mode(self):
        self.command("select", "external", "HDMI-A-2")
        state = json.loads(self.state.read_text())
        state["eDP-1"]["logical"] = {"x": 0, "y": 0}
        self.write_state(state)
        reply = self.command("status")
        self.assertIsNone(reply["mode"])
        self.assertEqual(reply["saved_mode"], "external")

    def test_menu_asks_for_target_and_applies_mode(self):
        state = json.loads(self.state.read_text())
        state["DP-1"] = screen("DP-1", 1920, 0)
        self.write_state(state)
        (self.root / "queue.json").write_text(json.dumps(["DP-1", "Extend"]))
        self.command("menu")
        self.assertEqual(json.loads(self.config().read_text())["external"]["connector"], "DP-1")
        self.assertEqual(json.loads(self.config().read_text())["mode"], "extend")

    def test_cancelled_menu_does_not_change_outputs(self):
        (self.root / "queue.json").write_text(json.dumps([None]))
        self.command("menu")
        self.assertFalse((self.root / "actions").exists())
        self.assertFalse(self.config().exists())


if __name__ == "__main__":
    unittest.main()
