#!/usr/bin/env python3
"""Live reference for parity tests. The CLI runs in Rust."""

import asyncio
import json
import secrets
import time
from contextlib import AsyncExitStack, asynccontextmanager

from handkitectl import DriverError, exec_cli
from live_frames import Preview
from live_path import decide, plan
from live_session import proposal


@asynccontextmanager
async def child(argv, *, agent=False):
    proc = await asyncio.create_subprocess_exec(
        *argv,
        stdin=asyncio.subprocess.PIPE if agent else asyncio.subprocess.DEVNULL,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.DEVNULL,
        limit=8192,
    )
    try:
        yield proc
    finally:
        if proc.stdin:
            proc.stdin.close()

        # Drain a partial frame so the subprocess transport can finish closing.
        async def drain():
            while await proc.stdout.read(65536):
                pass
            await proc.wait()

        if not agent and proc.returncode is None:
            proc.terminate()
        try:
            await asyncio.wait_for(drain(), 2)
        except TimeoutError:
            if proc.returncode is None:
                proc.kill()
            await asyncio.wait_for(drain(), 2)


async def drive(live, view, agent, preview, goal, group, *, more, prefetch):
    async def send(event):
        try:
            agent.stdin.write(json.dumps(event, separators=(",", ":"), allow_nan=False).encode() + b"\n")
            await asyncio.wait_for(agent.stdin.drain(), 2)
        except ConnectionError:
            raise DriverError("agent_disconnected") from None

    async def present(view):
        # A new, unguessable ID prevents pipelining taps against future revisions.
        view_id = secrets.token_hex(16)
        if preview:
            preview.bind(view["revision"])
        await send(dict(view, view_id=view_id))
        return view_id

    hello = {"type": "hello", "version": 1, "video": bool(preview), "goal": goal}
    if more:
        hello["more"] = True
    await send(hello)
    publisher = group.create_task(preview.publish(send)) if preview else None
    superseded = None
    while True:
        view_id = await present(view)
        if prefetch and preview and not superseded and live.remaining > 1:
            # Race only the pipe read. All MCP requests stay serial.
            pending = group.create_task(agent.stdout.readline())
            changed = group.create_task(preview.changed.wait())
            await asyncio.wait((pending, changed), return_when=asyncio.FIRST_COMPLETED)
            changed.cancel()
            if not pending.done():
                superseded = view_id
                preview.bind(None)
                refresh = {"type": "refresh", "revision": view["revision"]}
                view = await asyncio.to_thread(live.advance, refresh)
                # The outstanding pipe read may already contain an old tap.
                view_id = await present(view)
            command = proposal(await pending)
            if (
                superseded
                and command.get("view_id") == superseded
                and command.get("type") in ("tap", "refresh")
            ):
                command = proposal(await agent.stdout.readline())
        else:
            command = proposal(await agent.stdout.readline())
        if command == {"type": "stop"} or (more and command == {"type": "next", "view_id": view_id}):
            if publisher:
                publisher.cancel()
            return command["type"]
        if command.pop("view_id", None) != view_id:
            raise DriverError("stale_view")
        if preview:
            if command.get("type") == "tap":
                preview.check(command.pop("frame_id", None), time.monotonic())
                superseded = None
            preview.bind(None)
        # Keep video moving during the single synchronous MCP exchange.
        view = await asyncio.to_thread(live.advance, command)


async def run(live, agent_command, feed_command, goal, *, local_first=False, prefetch=False):
    goals = goal if isinstance(goal, list) else [goal]
    if local_first:
        goals = [plan(item) for item in goals]
    view = await asyncio.to_thread(live.start, video=bool(feed_command), local_first=local_first)
    agent = preview = None
    async with AsyncExitStack() as stack:
        for index, task in enumerate(goals):
            if index:
                refresh = {"type": "refresh", "revision": live.revision}
                view = await asyncio.to_thread(live.advance, refresh)
            if local_first:
                while command := decide(task, view):
                    if command["type"] == "stop":
                        break
                    view = await asyncio.to_thread(live.advance, command)
                    task["path"].pop(0)
                if command is not None:  # The final label matched.
                    continue
                if not agent_command:
                    raise DriverError("path_unresolved")
                task = json.dumps(task, ensure_ascii=False)
            if agent is None:
                agent = await stack.enter_async_context(child(agent_command, agent=True))
                feed = await stack.enter_async_context(child(feed_command)) if feed_command else None
                group = await stack.enter_async_context(asyncio.TaskGroup())
                if feed:
                    # Never interrupt a length-prefixed read between tasks.
                    preview = Preview()
                    reader = group.create_task(preview.receive(feed.stdout, live.device))
                    stack.callback(reader.cancel)
            more = index + 1 < len(goals)
            action = await drive(live, view, agent, preview, task, group, more=more, prefetch=prefetch)
            if action == "stop":
                return "agent_stopped"
        return "path_matched"


def read_tasks(stream, many):
    goals = []
    while line := stream.readline(4097):
        goal = line.strip()
        if len(goals) == 100 or len(line) > 4096 or not 1 <= len(goal) <= 4095:
            raise ValueError
        goals.append(goal)
        if not many:
            break
    if not goals:
        raise ValueError
    return goals


if __name__ == "__main__":
    exec_cli("live")
