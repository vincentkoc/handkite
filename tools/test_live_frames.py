import asyncio
import time
import unittest

from handkitectl import DriverError
from live_frames import Preview


class PreviewTests(unittest.IsolatedAsyncioTestCase):
    def test_duplicate_heartbeat_and_latest_only(self):
        feed = Preview()
        feed.bind(7)
        feed.push(b"old", 0)
        first = feed.packet(0)
        feed.ready.clear()
        for tick in (0.1, 0.2, 0.3):
            feed.push(b"old", tick)
            self.assertIsNone(feed.packet(tick))
        self.assertFalse(feed.ready.is_set())
        self.assertFalse(feed.changed.is_set())
        feed.push(b"old", 1)
        self.assertTrue(feed.ready.is_set())
        self.assertEqual(feed.packet(1), first)
        feed.push(b"drop", 1.01)
        self.assertTrue(feed.changed.is_set())
        feed.push(b"new", 1.02)
        with self.assertRaises(DriverError):
            feed.check(first["frame_id"], 1.03)
        self.assertEqual(feed.packet(1.1), {"type": "frame", "frame_id": 3, "revision": 7, "jpeg": "bmV3"})

    async def test_changes_wake_publisher_and_slow_writer_skips_backlog(self):
        feed = Preview()
        feed.bind(7)
        frames = asyncio.Queue()
        drain = asyncio.Event()

        async def send(packet):
            frames.put_nowait(packet["frame_id"])
            await drain.wait()

        async with asyncio.TaskGroup() as group:
            task = group.create_task(feed.publish(send))
            feed.push(b"a", time.monotonic())
            self.assertEqual(await asyncio.wait_for(frames.get(), 1), 1)
            for jpeg in (b"b", b"c", b"c"):
                feed.push(jpeg, time.monotonic())
            drain.set()
            self.assertEqual(await asyncio.wait_for(frames.get(), 1), 3)
            task.cancel()

    def test_fresh_emitted_frames_only_and_no_input_while_busy(self):
        feed = Preview()
        feed.bind(7)
        feed.push(b"one", 1)
        with self.assertRaises(DriverError):
            feed.check(1, 1)
        feed.packet(1)
        feed.check(1, 1.1)
        for frame_id, now in ((True, 1.1), (1, 3)):
            with self.assertRaises(DriverError):
                feed.check(frame_id, now)
        feed.bind(None)
        feed.push(b"one", 4)
        self.assertIsNone(feed.packet(4)["revision"])
        with self.assertRaises(DriverError):
            feed.check(2, 4)
        feed.bind(8)
        self.assertFalse(feed.changed.is_set())
        self.assertIsNone(feed.packet(5))

    async def test_binary_pipe_checks_device_and_truncation(self):
        for data, error in [
            (b"wrong\n", DriverError),
            (b"phone\n" + bytes(4), DriverError),
            (b"phone\n" + (4).to_bytes(4, "big") + b"a", asyncio.IncompleteReadError),
        ]:
            reader = asyncio.StreamReader()
            reader.feed_data(data)
            reader.feed_eof()
            feed = Preview()
            with self.assertRaises(error):
                await feed.receive(reader, "phone")
            self.assertIsNone(feed.jpeg)
