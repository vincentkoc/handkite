import asyncio
import json
import sys
import unittest
from pathlib import Path

from handkite_live import run
from handkitectl import DriverError
from live_path import follow
from test_live_session import controlled, view


def goal(path):
    return json.dumps({"app": "example.app", "path": path, "expect": "Done"})


class PathTest(unittest.IsolatedAsyncioTestCase):
    async def test_batch_validates_all_paths_before_acquiring_and_shares_limits(self):
        live = controlled(view(), view(8))
        with self.assertRaises(ValueError):
            await run(live, None, None, [goal(["Add"]), "bad"], local_first=True)
        self.assertEqual(live.phone.calls, [])
        check = json.dumps({"app": "example.app", "path": [], "expect": "Add"})
        self.assertEqual(await run(live, None, None, [check, check], local_first=True), "path_matched")
        self.assertEqual(live.remaining, 0)
        self.assertEqual(live.revision, 8)

    async def test_known_path_never_starts_external_programs(self):
        second = view(8, effect="changed")
        second["structuredContent"]["targets"][0]["label"] = "Done"
        live = controlled(view(), second)
        status = await run(live, ["unused"], ["unused"], goal(["Add"]), local_first=True)
        self.assertEqual(status, "path_matched")
        self.assertEqual(live.remaining, 0)

    async def test_ambiguity_hands_off_only_the_unfinished_path(self):
        second = view(8, effect="changed")
        targets = second["structuredContent"]["targets"]
        targets[0]["label"] = "More"
        targets.append(dict(targets[0], target_id="t_" + "b" * 32))
        live = controlled(view(), second)
        live.remaining = 2
        script = """
import json
assert json.loads(json.loads(input())["goal"])["path"] == ["More"]
view = json.loads(input())
assert view["revision"] == 8 and view["remaining"] == 1
print('{"type":"stop"}', flush=True)
"""
        agent = [sys.executable, "-B", "-c", script]
        await run(live, agent, None, goal(["Add", "More"]), local_first=True)
        self.assertEqual(len(live.phone.calls), 4)

    async def test_uncertain_delivery_or_context_never_delegates(self):
        for effect in ("changed", "pending"):
            second = view(8, effect=effect)
            second["structuredContent"]["metadata"]["state"]["foreground_app"] = "other.app"
            live = controlled(view(), second)
            with self.assertRaises((ValueError, DriverError)):
                await run(live, ["unused"], None, goal(["Add"]), local_first=True)
            self.assertEqual(len(live.phone.calls), 4)

    async def test_local_provider_uses_next_inventory(self):
        second = view(8, effect="changed")
        second["structuredContent"]["targets"][0]["label"] = "Done"
        live = controlled(view(), second)
        provider = [sys.executable, "-B", str(Path(__file__).with_name("live_path.py"))]
        await asyncio.wait_for(run(live, provider, None, goal(["Add"])), 5)
        self.assertEqual(live.revision, 8)
        self.assertEqual(len(live.phone.calls), 4)

    async def test_stdio_agent_asks_for_next_only_after_matching(self):
        check = json.dumps({"app": "example.app", "path": [], "expect": "Add"})
        live = controlled(view(), view(8))
        agent = [sys.executable, "-B", str(Path(__file__).with_name("live_path.py"))]
        await asyncio.wait_for(run(live, agent, None, [check, check]), 5)
        self.assertEqual(live.revision, 8)

    def test_no_guess_or_partial_path(self):
        row = {"label": "Add", "target_id": "first", "text_only": False}
        state = {
            "type": "view",
            "revision": 7,
            "view_id": "id",
            "app": "example.app",
            "targets": [row],
            "remaining": 1,
            "can_tap": True,
        }
        for update in (
            {"targets": []},
            {"targets": [row, row]},
            {"remaining": 0},
            {"app": "other.app"},
            {"can_tap": False},
            {"targets": [dict(row, text_only=True)]},
        ):
            hello = {"type": "hello", "version": 1, "video": False, "goal": goal(["Add"])}
            with self.assertRaises(ValueError):
                follow(hello, lambda update=update: dict(state, **update), self.fail)
