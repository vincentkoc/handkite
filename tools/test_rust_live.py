"""Exercise the installed CLI protocol against the same counter as the Python reference."""

import asyncio
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from test_handkite_live import FEED, PROGRAM
from test_live_bridge import MCP, MEDIA, Counter
from test_live_session import TARGET

CLI = MCP.with_name("handkitectl")
CAPS = "observation,navigation,interaction"
READ = """
import json, sys
def read():
    return json.loads(sys.stdin.readline())
def send(cmd):
    print(json.dumps(cmd), flush=True)
hello, v = read(), read()
assert hello['version'] == 1
def propose(kind, v):
    send(dict(type=kind, revision=v['revision'], view_id=v['view_id']))
"""


def request(name, **args):
    return json.dumps({"tool": "handkite_" + name, "arguments": args}) + "\n"


@unittest.skipUnless(CLI.is_file(), "build handkitectl")
class RustLive(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.counter = Counter()
        directory = tempfile.TemporaryDirectory(prefix="hk")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.socket = str(self.root / "phone.sock")
        server = await asyncio.start_unix_server(lambda r, w: self.counter.serve(r, w), path=self.socket)
        self.addAsyncCleanup(server.wait_closed)
        self.addCleanup(server.close)

    async def run_cli(self, *args, data="", wda=False, agent=None, mode="live", fail=False, pipe=False):
        endpoint = ["--wda-socket" if wda else "--socket", self.socket, "--device", "phone"]
        if pipe:
            endpoint = ["--", MCP, *endpoint]
        tail = ["--agent", sys.executable, "-B", "-c", agent] if agent else []
        proc = await asyncio.create_subprocess_exec(
            CLI, mode, *endpoint, *args, *tail,
            stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE
        )
        try:
            stdout, stderr = await asyncio.wait_for(proc.communicate(data.encode()), 10)
        finally:
            if proc.returncode is None:
                proc.kill()
                await proc.wait()
        self.assertEqual(proc.returncode, 2 if fail else 0, stderr)
        self.assertNotIn(b"private", stderr)
        self.assertNotIn(b"example.app", stderr)
        return [json.loads(line) for line in stdout.splitlines()]

    def methods(self):
        return [r["method"] for r in self.counter.requests]

    async def test_caller_pipe_modes_survive_exit(self):
        for blocking in (True, False):
            r, w = os.pipe()
            out, writer = os.pipe()
            os.close(w)
            try:
                for fd in (r, writer):
                    os.set_blocking(fd, blocking)
                await asyncio.to_thread(
                    subprocess.run, [CLI, "client", "--socket", self.socket, "--device", "phone"],
                    stdin=r, stdout=writer, check=True, timeout=5,
                )
                self.assertEqual([os.get_blocking(fd) for fd in (r, writer)], [blocking] * 2)
            finally:
                for fd in (r, writer, out):
                    os.close(fd)

    async def test_legacy_entry_points_start_the_rust_cli(self):
        for name in ["handkitectl.py", "handkite_live.py"]:
            script = Path(__file__).with_name(name)
            result = await asyncio.to_thread(
                subprocess.run, [sys.executable, "-B", script, "--bin-dir", CLI.parent, "--help"],
                check=True, capture_output=True, timeout=5
            )
            self.assertIn(b"handkitectl client", result.stdout)
            self.assertIn(b"handkitectl live", result.stdout)

    async def test_persistent_native_client(self):
        result = await self.run_cli(mode="client", data=request("status") + request("observe"))
        self.assertEqual(len(result), 2)
        self.assertEqual([r["kind"] for r in self.counter.requests], ["status", "observe_tree"])
        for row in result:
            payload = json.loads(row["result"]["content"][0]["text"])
            self.assertEqual(payload["revision_scope"], "read_only")
            self.assertEqual(payload["allowed_actions"], [])
            self.assertIn("elapsed_ms", row)

    @unittest.skipUnless(MCP.is_file(), "build handkite-mcp")
    async def test_pipe_compatibility(self):
        rows = await self.run_cli(mode="client", data=request("status") * 2, pipe=True)
        self.assertEqual(len(rows), 2)
        self.assertEqual(self.methods(), ["native_read"] * 2)

    async def test_driver_stops_on_refusal_and_duplicate_arguments(self):
        rows = await self.run_cli(mode="client", data=request("acquire_control") + request("status"), fail=True)
        self.assertEqual(rows[0]["result"]["structuredContent"]["delivery"], "not_sent")
        await self.run_cli(mode="client", data='{"tool":"handkite_status","arguments":{"a":1,"a":2}}' + "\n", fail=True)
        self.assertEqual(self.methods(), [])

    async def test_implicit_revision_and_release_on_eof(self):
        script = (request("acquire_control") + request("observe", targets=True, image="omit", tree_format="elements")
                  + request("step", target_id=TARGET))
        rows = await self.run_cli("--capabilities", CAPS, data=script, mode="client", wda=True)
        self.assertEqual(rows[-1]["result"]["structuredContent"]["effect"], "changed")
        self.assertEqual(self.methods(), ["acquire", "observe_targets", "act_element", "observe_targets", "release"])
        self.assertEqual(self.counter.requests[2]["expected_revision"], 7)

    async def test_native_batch_and_status_projection(self):
        agent = READ + """
assert v["backend"] == "native" and not v["can_tap"] and not v["targets"]
assert hello["goal"] == "a" and hello["more"] and v["accessibility_tree"]
propose("status", v)
s = read()
assert s["foreground"] and "accessibility_tree" not in s and s["revision"] > v["revision"]
send(dict(type="next", view_id=s["view_id"]))
hello, v = read(), read()
assert hello["goal"] == "b" and v["remaining"] == 0
assert v["view_id"] != s["view_id"] and v["accessibility_tree"]
send(dict(type="stop"))
"""
        rows = await self.run_cli("--tasks-stdin", "--limit", "2", data="a\nb\n", agent=agent)
        self.assertEqual(rows, [{"status": "agent_stopped", "steps": 2}])
        self.assertEqual([r["kind"] for r in self.counter.requests], ["observe_tree", "status", "observe_tree"])

    async def test_status_only_never_reads_tree(self):
        await self.run_cli("--status-only", agent=READ + """
assert v["foreground"] and "accessibility_tree" not in v
propose("refresh", v)
assert read()["foreground"]
send(dict(type="stop"))
""")
        self.assertEqual([r["kind"] for r in self.counter.requests], ["status", "status"])

    def previews(self, app="example.app", device="phone"):
        original = self.counter.reply

        def reply(request):
            if isinstance(request.get("kind"), dict):
                self.counter.requests.append(request)
                self.assertIn(request["kind"]["preview"]["level"], range(3))
                n = len(self.counter.requests)
                return {
                    "type": "preview",
                    "device": device,
                    "app": app,
                    "jpeg": "/9j/2Q==" if n == 2 else "/9gA/9k=",
                }
            return original(request)

        self.counter.reply = reply

    async def test_native_preview_rebinds_after_one_change_without_a_feed_binary(self):
        self.previews()
        rows = await self.run_cli(
            "--share-screen",
            "--prefetch",
            "--limit",
            "2",
            agent=READ
            + """
assert hello["video"] and not v["can_tap"]
first = read()
assert first["type"] == "frame" and first["revision"] == v["revision"]
fresh = read()
assert fresh["type"] == "view" and fresh["revision"] > v["revision"]
propose("refresh", v)
frame = read()
assert frame["revision"] == fresh["revision"] and frame["frame_id"] > first["frame_id"]
propose("status", fresh)
status = read()
assert status["foreground"] and "accessibility_tree" not in status
send({"type":"stop"})
""",
        )
        self.assertEqual(rows, [{"status": "agent_stopped", "steps": 2}])
        self.assertEqual(set(self.methods()), {"native_read"})
        kinds = [r["kind"] for r in self.counter.requests if isinstance(r["kind"], str)]
        self.assertEqual(kinds, ["observe_tree", "observe_tree", "status"])

    @unittest.skipUnless(shutil.which("node"), "install Node for the media fixture")
    async def test_native_media_adapter_reuses_one_stream_without_a_viewport(self):
        self.previews()
        media = MEDIA.replace("viewport: [100, 200], ", "").replace("computer.click", "computer.inspect")
        rows = await self.run_cli(
            "--share-screen",
            "--tasks-stdin",
            "--agent",
            "node",
            "--input-type=module",
            "-e",
            media,
            data="Add once\nAdd again\n",
        )
        self.assertEqual(rows, [{"status": "agent_stopped", "steps": 1}])
        self.assertEqual(set(self.methods()), {"native_read"})
        self.assertEqual(sum(r["kind"] == "observe_tree" for r in self.counter.requests), 2)

    async def test_native_preview_rejects_another_app_or_device_without_fallback(self):
        for mismatch in ({"app": "wrong"}, {"device": "other"}):
            self.counter = Counter()
            self.previews(**mismatch)
            await self.run_cli("--share-screen", agent=READ + '\nread()\nsend({"type":"stop"})', fail=True)
            self.assertEqual(self.methods(), ["native_read", "native_read"])

    async def test_runner_actions_and_invalid_batches_fail_before_dispatch(self):
        for args in (["--allow-taps"], ["--share-screen", "--status-only"], ["--prefetch"], ["--limit", "0"],
                     ["--local-first", "--task-stdin"]):
            await self.run_cli(*args, agent=READ, fail=True, data='{"app":"a","path":[],"expect":"b"}\n')
        await self.run_cli("--local-first", "--task-stdin", data='["example.app", [], "Add"]',
                           wda=True, fail=True)
        for data in ("", "a\n\n", "x" * 4096, "a\n" * 101):
            await self.run_cli("--tasks-stdin", data=data, agent=READ, fail=True)
        self.assertEqual(self.methods(), [])

    async def test_bad_agent_never_dispatches_input(self):
        for script in (
            'send(dict(cmd, view_id="private"))', 'send(dict(cmd, revision=True))',
            'send(dict(cmd, target_id="e1"))', 'send(dict(cmd, extra=True))',
            'print(\'{"type":"stop","type":"stop"}\', flush=True)',
            'print(" " * 8192 + "{}", flush=True)', 'print("{}", end="", flush=True)',
        ):
            self.counter = Counter()
            await self.run_cli("--task-stdin", "--allow-taps", agent=PROGRAM + script,
                               data="Add once\n", wda=True, fail=True)
            self.assertEqual(self.methods(), ["acquire", "observe_targets", "release"])

    async def test_local_path_and_handoff(self):
        path = {"app": "example.app", "path": ["Add"], "expect": "Add"}
        rows = await self.run_cli("--task-stdin", "--local-first", "--allow-taps",
                                  data=json.dumps(path), wda=True)
        self.assertEqual(rows, [{"status": "path_matched", "steps": 1}])
        path["expect"] = "missing"
        await self.run_cli("--task-stdin", "--local-first", "--allow-taps", data=json.dumps(path),
                           wda=True, agent=READ + """
assert json.loads(hello["goal"])["path"] == []
assert v["effect"] == "changed" and "value" not in v["targets"][0]
send(dict(type="stop"))
""")
        self.assertEqual(self.counter.count, 2)
        self.assertEqual(self.methods().count("release"), 2)

    def feed(self, script):
        path = self.root / "handkite-feed"
        path.write_text("#!/usr/bin/env python3\n" + script)
        path.chmod(0o700)
        return ["--bin-dir", str(self.root), "--share-screen", "--allow-taps"]

    @unittest.skipUnless(shutil.which("node"), "install Node for the media fixture")
    async def test_media_two_tasks_reuse_one_lease(self):
        rows = await self.run_cli(*self.feed(FEED), "--tasks-stdin", "--agent", "node",
                                  "--input-type=module", "-e", MEDIA, wda=True, data="Add once\nAdd again\n")
        self.assertEqual(rows, [{"status": "agent_stopped", "steps": 3}])
        self.assertEqual(self.counter.count, 2)
        self.assertEqual(self.methods(), ["acquire", "observe_targets", "act_element", "observe_targets",
                                          "observe_targets", "act_element", "observe_targets", "release"])

    async def test_feed_identity_and_frame_binding(self):
        for feed in [FEED.replace("phone", "other"), FEED]:
            await self.run_cli(*self.feed(feed), "--task-stdin", data="Add once\n", wda=True, fail=True,
                               agent=PROGRAM + 'send(dict(cmd, frame_id=0))')
        self.assertEqual(self.counter.count, 0)
        self.assertEqual(self.methods().count("release"), 2)


    async def test_prefetch_discards_old_partial_tap(self):
        marker = repr(str(self.root / "change"))
        feed = FEED.replace("while True:", f"""
import os
while not os.path.exists({marker}):
    out.write((4).to_bytes(4,'big') + b'old!')
    out.flush()
    time.sleep(.02)
while True:""")
        agent = PROGRAM + f"""
raw = json.dumps(cmd)
sys.stdout.write(raw[:12])
sys.stdout.flush()
open({marker}, "x").close()
fresh = read()
while fresh["type"] == "frame":
    fresh = read()
assert fresh["type"] == "view" and fresh["revision"] == 8 and fresh["remaining"] == 1
print(raw[12:], flush=True)
send(dict(type="stop"))
"""
        rows = await self.run_cli(*self.feed(feed), "--task-stdin", "--prefetch", "--limit", "2",
                                  data="Add once\n", agent=agent, wda=True)
        self.assertEqual(rows[0]["steps"], 1)
        self.assertEqual(self.methods(), ["acquire", "observe_targets", "observe_targets", "release"])

    async def test_pending_effect_stops_after_one_input(self):
        class Pending(Counter):
            def reply(self, req):
                value = super().reply(req)
                if self.count and req["method"] == "observe_targets":
                    value["observation"]["effect_updates"] = []
                return value

        self.counter = Pending()
        await self.run_cli("--task-stdin", "--allow-taps", wda=True, data="Add once\n", fail=True,
                           agent=PROGRAM + 'send(cmd)\nsend(cmd)\nsend(dict(type="stop"))')
        self.assertEqual(self.counter.count, 1)
        self.assertEqual(self.methods()[-1], "release")

    async def test_budget_and_disconnect_release_control(self):
        for script in ('propose("refresh", v)\npropose("refresh", read())',
                       'import time\ntime.sleep(5)'):
            await self.run_cli("--seconds", "1", "--allow-taps", "--limit", "1",
                               agent=READ + script, wda=True, fail=True)
        self.assertEqual(self.methods(), ["acquire", "observe_targets", "observe_targets", "release",
                                          "acquire", "observe_targets", "release"])

    async def test_status_app_drift_stops(self):
        class Drift(Counter):
            def reply(self, req):
                value = super().reply(req)
                if self.revision > 7:
                    value["status"]["state"]["foreground_app"] = "other.app"
                return value

        self.counter = Drift()
        await self.run_cli("--status-only", agent=READ + 'propose("status", v)\nread()\nsend(dict(type="stop"))',
                           fail=True)
        self.assertEqual(self.methods(), ["native_read", "native_read"])
