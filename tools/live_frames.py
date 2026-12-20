"""Lossy preview for a single Live session. Frames never grant input authority."""

import asyncio
import base64
import time

from handkitectl import DriverError


class Preview:
    def __init__(self):
        self.sequence = 0
        self.ready = asyncio.Event()
        self.changed = asyncio.Event()
        self.bind(None)

    def bind(self, revision):
        # Invalidate even a byte-identical frame when input starts or a view changes.
        self.revision = revision
        self.jpeg = None
        self.received = None
        self.emitted = None
        self.sent_at = None
        self.ready.clear()
        self.changed.clear()

    def push(self, jpeg, now):
        self.received = now
        if self.jpeg != jpeg:
            if self.emitted is not None:
                self.changed.set()
            self.sequence += 1
            self.jpeg = jpeg
        if self.emitted != self.sequence or now - self.sent_at >= 1:
            self.ready.set()

    def packet(self, now):
        if self.jpeg is None or now - self.received > 1:
            return None
        if self.emitted == self.sequence and now - self.sent_at < 1:
            return None
        self.emitted = self.sequence
        self.sent_at = now
        return {
            "type": "frame",
            "frame_id": self.sequence,
            "revision": self.revision,
            "jpeg": base64.b64encode(self.jpeg).decode("ascii"),
        }

    def check(self, frame_id, now):
        if (
            type(frame_id) is not int
            or self.revision is None
            or self.emitted != frame_id
            or frame_id != self.sequence
            or now - self.received > 1
            or now - self.sent_at > 2
        ):
            raise DriverError("stale_frame")

    async def receive(self, reader, device):
        if await asyncio.wait_for(reader.readline(), 15) != device.encode("ascii") + b"\n":
            raise DriverError("feed_device_mismatch")
        while True:
            async with asyncio.timeout(5):
                size = int.from_bytes(await reader.readexactly(4), "big")
                if not 4 <= size <= 4 * 1024 * 1024:
                    raise DriverError("invalid_frame_length")
                jpeg = await reader.readexactly(size)
            self.push(jpeg, time.monotonic())

    async def publish(self, send):
        while True:
            # A slow writer coalesces a burst into one latest frame.
            await self.ready.wait()
            self.ready.clear()
            packet = self.packet(time.monotonic())
            if packet:
                await send(packet)
