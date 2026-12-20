"""Run the real MCP executable against an in-memory counter over a private socket."""

import asyncio
import json
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

from handkite_live import run
from handkitectl import Session
from live_session import LiveSession
from test_handkite_live import FEED
from test_live_session import TARGET

ROOT = Path(__file__).resolve().parents[1]
MCP = ROOT / "target/debug/handkite-mcp"
ADAPTER = (ROOT / "tools/handkite_media.mjs").as_uri()

# Inject the same interface as a live provider without any network or account.
MEDIA = """
import { runMedia } from ADAPTER;
await runMedia({viewport: [100, 200], createMedia: ({source}) => ({
    frames: [], size: [200, 400], original: [300, 600], over: false,
    async open() { this.goals = ['Add once', 'Add again']; },
    text(goal) {
        if (goal !== this.goals.shift()) throw Error();
        this.sent = false;
    },
    async next() {
        if (this.sent) {
            return {type: 'cmd', command: {type: 'computer.finish'}};
        }
        this.sent = true;
        const at = 10.123 + this.frames.length;
        const picture = await source();
        if (picture === this.frames[0]?.picture) throw Error();
        this.frames.push({at, picture});
        return {type: 'cmd', ntp: Math.round(at * 1000) + 2208988800000, command: {type: 'computer.click', x: 40, y: 60}};
    },
    async close() {},
}) });
""".replace("ADAPTER", json.dumps(ADAPTER))


class Counter:
    def __init__(self):
        self.requests = []
        self.count = 0
        self.revision = 6

    def reply(self, request):
        method = request["method"]
        self.requests.append(request)
        if method == "native_read":
            self.revision += 1
            if request["kind"] == "status":
                return {
                    "type": "status",
                    "status": {
                        "backend": "native",
                        "device": "phone",
                        "revision": self.revision,
                        "state": {"lock": "uncertain", "wda_ready": False, "foreground_app": "example.app"},
                        "window": {"started_unix_ms": 1, "finished_unix_ms": 2},
                    },
                }
            return {
                "type": "observed_outline",
                "navigation_only": False,
                "observation": {
                    "backend": "native",
                    "device": "phone",
                    "revision": self.revision,
                    "state": {"lock": "uncertain", "wda_ready": False, "foreground_app": "example.app"},
                    "window": {"started_unix_ms": 1, "finished_unix_ms": 2},
                    "accessibility_tree": '<AppiumAUT><XCUIElementTypeButton label="Add"/></AppiumAUT>',
                    "screenshot_format": "png",
                    "screenshot_base64": "AQ==",
                },
            }
        update = {"target_id": TARGET, "token": 31, "effect": "changed", "region": [10, 20, 20, 20]}
        if method == "acquire":
            return {"type": "acquired", "lease": "1" * 32}
        if method == "release":
            return {"type": "released"}
        if method == "act_element":
            self.count += 1
            return {
                "type": "element_acted",
                "receipt": {"action_kind": "tap_element", "accepted": True},
                "effect": "pending",
                "effect_updates": [dict(update, effect="pending")],
                "targets": [],
            }
        if method != "observe_targets":
            return {"type": "error", "code": "Adapter"}
        self.revision += 1
        target = {
            "target_id": TARGET,
            "kind": "Button",
            "source": "native",
            "label": "Add",
            "value": str(self.count),
            "can_type": False,
            "text_only": False,
            "value_truncated": False,
            "rect": update["region"],
        }
        return {
            "type": "observed_targets",
            "targets": [target],
            "observation": {
                "device": "phone",
                "revision": self.revision,
                "state": {"lock": "unlocked", "wda_ready": True, "foreground_app": "example.app"},
                "window": {"started_unix_ms": 1, "finished_unix_ms": 2},
                "accessibility_tree": '<AppiumAUT><XCUIElementTypeButton label="Add"/></AppiumAUT>',
                "screenshot_format": "png",
                "screenshot_base64": "AQ==",
                "effect_updates": [update] if self.count else [],
            },
        }

    async def serve(self, reader, writer):
        try:
            request = json.loads(await reader.readline())
            writer.write(json.dumps(self.reply(request)).encode() + b"\n")
            await writer.drain()
        finally:
            writer.close()
            await writer.wait_closed()


@unittest.skipUnless(MCP.is_file() and shutil.which("node"), "build handkite-mcp and install Node")
class BridgeTest(unittest.IsolatedAsyncioTestCase):
    async def test_default_runner_reads_twice_without_input_or_wda(self):
        counter = Counter()
        with tempfile.TemporaryDirectory(prefix="hk") as directory:
            path = str(Path(directory) / "service.sock")
            async with await asyncio.start_unix_server(counter.serve, path=path):
                phone = Session([MCP, "--socket", path, "--device", "phone"], timeout=5)
                await asyncio.to_thread(phone.__enter__)
                try:
                    live = LiveSession(phone)
                    first = await asyncio.to_thread(live.start)
                    self.assertEqual(first["backend"], "native")
                    self.assertIn("Add", first["accessibility_tree"])
                    self.assertFalse(first["can_tap"])
                    self.assertEqual(first["targets"], [])
                    second = await asyncio.to_thread(live.advance, {"type": "refresh", "revision": 7})
                    self.assertEqual(second["revision"], 8)
                    status = await asyncio.to_thread(live.advance, {"type": "status", "revision": 8})
                    self.assertTrue(status["foreground"])
                    self.assertNotIn("accessibility_tree", status)
                    self.assertIsNone(phone.revision)
                    self.assertFalse(phone.control)
                finally:
                    await asyncio.to_thread(phone.close)
        self.assertEqual([r["method"] for r in counter.requests], ["native_read"] * 3)
        self.assertEqual(
            [r["kind"] for r in counter.requests], ["observe_outline", "observe_outline", "status"]
        )

    async def exercise(self, goals, media=MEDIA):
        counter = Counter()
        with tempfile.TemporaryDirectory(prefix="hk") as directory:
            path = str(Path(directory) / "service.sock")
            async with await asyncio.start_unix_server(counter.serve, path=path):
                phone = Session(
                    [
                        MCP,
                        "--wda-socket",
                        path,
                        "--device",
                        "phone",
                        "--capabilities",
                        "observation,navigation,interaction",
                    ],
                    timeout=5,
                )
                await asyncio.to_thread(phone.__enter__)
                try:
                    live = LiveSession(phone, allow_taps=True)
                    await asyncio.wait_for(
                        run(
                            live,
                            ["node", "--input-type=module", "-e", media],
                            [sys.executable, "-B", "-c", FEED],
                            goals,
                        ),
                        8,
                    )
                    self.assertEqual(live.revision, counter.revision)
                    self.assertEqual(phone.targets[0]["value"], str(counter.count))
                finally:
                    await asyncio.to_thread(phone.close)
        return counter

    async def test_two_goals_share_media_and_lease_with_distinct_inputs(self):
        counter = await self.exercise(["Add once", "Add again"])
        self.assertEqual(
            [r["method"] for r in counter.requests],
            [
                "acquire",
                "observe_targets",
                "act_element",
                "observe_targets",
                "observe_targets",
                "act_element",
                "observe_targets",
                "release",
            ],
        )
        self.assertEqual(counter.count, 2)
        self.assertEqual(counter.revision, 10)

    async def test_provider_stop_ends_the_whole_session(self):
        counter = await self.exercise(
            ["Add once", "Add again"], MEDIA.replace("computer.finish", "computer.stop")
        )
        self.assertEqual(counter.count, 1)
        self.assertEqual(counter.revision, 8)

    async def test_media_command_through_real_mcp_and_incremental_readback(self):
        counter = await self.exercise("Add once")
        self.assertEqual(
            [r["method"] for r in counter.requests],
            ["acquire", "observe_targets", "act_element", "observe_targets", "release"],
        )
        self.assertEqual(counter.requests[2]["action"], {"kind": "tap", "target_id": TARGET})
        self.assertEqual(counter.requests[3]["since_revision"], 7)
        self.assertEqual(counter.count, 1)
