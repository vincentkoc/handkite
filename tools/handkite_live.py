#!/usr/bin/env python3
"""Host a trusted local agent for a bounded Handkite session (Python 3.11+)."""

import argparse
import asyncio
import json
import secrets
import sys
import time
from contextlib import AsyncExitStack, asynccontextmanager
from pathlib import Path

from handkitectl import DriverError, Session
from live_frames import Preview
from live_path import decide, plan
from live_session import LiveSession, proposal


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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--bin-dir", type=Path, default=Path.home() / "Library/Application Support/Handkite/releases/current"
    )
    parser.add_argument("--allow-taps", action="store_true")
    parser.add_argument(
        "--status-only", action="store_true", help="check Runner foreground state without capture"
    )
    parser.add_argument("--share-screen", action="store_true")
    parser.add_argument("--prefetch", action="store_true", help="refresh targets once on a video change")
    tasks = parser.add_mutually_exclusive_group()
    tasks.add_argument("--task-stdin", action="store_true", help="read one task line for the agent")
    tasks.add_argument(
        "--tasks-stdin", action="store_true", help="reuse the session for up to 100 task lines"
    )
    parser.add_argument("--local-first", action="store_true", help="resolve exact labels before delegation")
    parser.add_argument("--limit", type=int, default=12)
    parser.add_argument("--seconds", type=int, default=120)
    parser.add_argument("--agent", nargs=argparse.REMAINDER, help="trusted program and arguments")
    args = parser.parse_args()
    if args.prefetch and not args.share_screen:
        parser.error("--prefetch requires --share-screen")
    if args.local_first and not (args.task_stdin or args.tasks_stdin):
        parser.error("--local-first requires --task-stdin or --tasks-stdin")
    if not (args.agent or args.local_first) or not 1 <= args.seconds <= 900 or not 1 <= args.limit <= 100:
        parser.error("supply an agent or --local-first, 1-900 seconds and 1-100 steps")
    try:
        goal = read_tasks(sys.stdin, args.tasks_stdin) if args.task_stdin or args.tasks_stdin else None
    except ValueError:
        parser.error("expected 1-100 nonempty task lines of at most 4095 characters each")
    directory = args.bin_dir.resolve()
    caps = "observation,navigation,interaction" if args.allow_taps else "observation"
    mcp = [directory / "handkite-mcp", "--service", "--capabilities", caps]
    feed = [directory / "handkite-feed", "--service", "--share-screen"] if args.share_screen else None
    try:
        # asyncio.run joins outstanding to_thread work before Session closes the MCP pipe.
        with Session(mcp) as phone:
            live = LiveSession(
                phone, allow_taps=args.allow_taps, limit=args.limit, status_only=args.status_only
            )
            task = run(live, args.agent, feed, goal, local_first=args.local_first, prefetch=args.prefetch)
            status = asyncio.run(asyncio.wait_for(task, args.seconds))
            print(json.dumps({"status": status, "steps": args.limit - live.remaining}))
    except (
        DriverError,
        ExceptionGroup,
        KeyboardInterrupt,
        OSError,
        ValueError,
        TypeError,
        KeyError,
        asyncio.IncompleteReadError,
        RuntimeError,
    ):
        # Never print raw agent messages, screen data or an exception with embedded content.
        print(
            "handkite-live: stopped without completion proof. Inspect the phone before any further input.",
            file=sys.stderr,
        )
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
