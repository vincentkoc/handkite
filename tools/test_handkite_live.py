import asyncio
import io
import json
import sys
import unittest
from types import SimpleNamespace

from handkite_live import drive, read_tasks, run
from handkitectl import DriverError
from live_frames import Preview
from test_live_session import controlled, view

PROGRAM = """
import json, sys
def read():
    return json.loads(sys.stdin.readline())
def send(value):
    print(json.dumps(value), flush=True)
hello = read()
assert hello["goal"] == "Add once"
view = read()
cmd = {"type": "tap", "target_id": view["targets"][0]["target_id"],
       "revision": view["revision"], "view_id": view["view_id"]}
if hello["video"]:
    frame = read()
    assert frame["type"] == "frame" and frame["revision"] == 7
    cmd["frame_id"] = frame["frame_id"]
"""

FEED = """
import sys, time
out = sys.stdout.buffer
out.write(b'phone\\n')
while True:
    out.write((4).to_bytes(4,'big') + b'jpeg')
    out.flush()
    time.sleep(.02)
"""


async def exercise(live, script, *, video=False):
    agent = [sys.executable, "-B", "-c", PROGRAM + script]
    feed = [sys.executable, "-B", "-c", FEED] if video else None
    await asyncio.wait_for(run(live, agent, feed, "Add once"), 6)


class HostTests(unittest.IsolatedAsyncioTestCase):
    def test_task_batch_is_finite_and_explicit(self):
        self.assertEqual(read_tasks(io.StringIO("one\ntwo\n"), False), ["one"])
        self.assertEqual(read_tasks(io.StringIO("one\ntwo\n"), True), ["one", "two"])
        for data in ("", "one\n\n", "x" * 4096, "a\n" * 101):
            with self.assertRaises(ValueError):
                read_tasks(io.StringIO(data), True)

    async def test_next_keeps_agent_and_feed_but_consumes_a_fresh_revision(self):
        agent = (
            PROGRAM
            + """
assert hello["more"]
send({"type":"next", "view_id":view["view_id"]})
reply = read()
while reply["type"] == "frame":
    reply = read()
assert reply["type"] == "hello" and reply["goal"] == "second" and "more" not in reply
fresh = read()
assert fresh["revision"] == 8 and fresh["view_id"] != view["view_id"] and fresh["remaining"] == 0
picture = read()
assert picture["revision"] == 8 and picture["frame_id"] > frame["frame_id"]
send({"type":"stop"})
"""
        )
        live = controlled(view(), view(8))
        cmd = [sys.executable, "-B", "-c"]
        async with asyncio.timeout(5):
            await run(live, cmd + [agent], cmd + [FEED], ["Add once", "second"])
        self.assertEqual(
            [p.get("name") for _, p in live.phone.calls],
            [None, "handkite_acquire_control", "handkite_observe", "handkite_observe"],
        )

    async def test_stop_ends_batch_and_bad_next_cannot_advance(self):
        for script in ('send({"type":"stop"})', 'send({"type":"next","view_id":"wrong"})'):
            live = controlled(view())
            task = run(live, [sys.executable, "-B", "-c", PROGRAM + script], None, ["Add once", "second"])
            if "wrong" in script:
                with self.assertRaises(ExceptionGroup):
                    await task
            else:
                self.assertEqual(await task, "agent_stopped")
            self.assertEqual(len(live.phone.calls), 3)

    async def test_prefetch_replaces_view_during_thinking_without_retargeting_input(self):
        live = controlled(view(), view(8), view(9, effect="changed"))
        live.remaining = 4
        events = asyncio.Queue()
        sink = SimpleNamespace(
            write=lambda data: events.put_nowait(json.loads(data)), drain=lambda: asyncio.sleep(0)
        )
        agent = SimpleNamespace(stdout=asyncio.StreamReader(), stdin=sink)
        feed = SimpleNamespace(stdout=asyncio.StreamReader())
        feed.stdout.feed_data(b"phone\n")

        async def frame(image):
            feed.stdout.feed_data(len(image).to_bytes(4, "big") + image)
            event = await events.get()
            self.assertEqual(event["type"], "frame")
            return event

        def tap(state, packet):
            cmd = {
                "type": "tap",
                "view_id": state["view_id"],
                "revision": state["revision"],
                "frame_id": packet["frame_id"],
                "target_id": state["targets"][0]["target_id"],
            }
            agent.stdout.feed_data(json.dumps(cmd).encode() + b"\n")

        async with asyncio.timeout(3), asyncio.TaskGroup() as group:
            preview = Preview()
            reader = group.create_task(preview.receive(feed.stdout, "phone"))
            host = group.create_task(
                drive(live, live.start(), agent, preview, None, group, more=False, prefetch=True)
            )
            self.assertEqual((await events.get())["type"], "hello")
            first = await events.get()
            old = await frame(b"old!")
            feed.stdout.feed_data(b"\0\0\0\4old!")
            await frame(b"new!")
            fresh = await events.get()
            self.assertEqual(fresh["revision"], 8)
            self.assertEqual(fresh["remaining"], 3)
            self.assertNotEqual(first["view_id"], fresh["view_id"])
            tap(first, old)
            await frame(b"more")
            tap(fresh, await frame(b"last"))
            self.assertEqual((await events.get())["revision"], 9)
            agent.stdout.feed_data(b'{"type":"stop"}\n')
            await host
            reader.cancel()
        self.assertEqual(
            [p["name"] for _, p in live.phone.calls[2:]],
            ["handkite_observe", "handkite_observe", "handkite_step"],
        )
        self.assertEqual(live.phone.calls[-1][1]["arguments"]["expected_revision"], 8)

    async def test_external_agent_with_and_without_video(self):
        for video in (False, True):
            live = controlled(view(), view(8, effect="changed"))
            await exercise(
                live,
                """
send(cmd)
reply = read()
while reply["type"] == "frame":
    reply = read()
assert reply["type"] == "view" and reply["revision"] == 8
assert reply["effect"] == "changed" and reply["view_id"] != view["view_id"]
send({"type":"stop"})
""",
                video=video,
            )
            self.assertEqual(len(live.phone.calls), 4)

    async def test_agent_disconnect_while_flushing_a_view_stops_the_session(self):
        async def disconnected():
            raise ConnectionResetError()

        agent = SimpleNamespace(stdin=SimpleNamespace(write=lambda data: None, drain=disconnected))
        with self.assertRaisesRegex(DriverError, "agent_disconnected"):
            await drive(None, None, agent, None, None, None, more=False, prefetch=False)

    async def test_prequeued_tap_and_lost_agent_stop_without_replay(self):
        for end in ("send(cmd)", "sys.exit(1)"):
            live = controlled(view(), view(8, effect="changed"))
            with self.assertRaises(ExceptionGroup) as caught:
                await exercise(live, "send(cmd)\n" + end)
            self.assertIsInstance(caught.exception.exceptions[0], DriverError)
            self.assertEqual(len(live.phone.calls), 4)

    async def test_unsent_video_frame_is_rejected(self):
        live = controlled(view())
        with self.assertRaises(ExceptionGroup) as caught:
            await exercise(live, "cmd['frame_id'] += 1\nsend(cmd)", video=True)
        self.assertRegex(str(caught.exception.exceptions[0]), "stale_frame")
        self.assertEqual(len(live.phone.calls), 3)
