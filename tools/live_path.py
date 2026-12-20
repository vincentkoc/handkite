"""Follow exact visible labels within one named app, locally or over stdio."""

import json
import sys

from handkitectl import DriverError
from live_session import fields


def plan(goal):
    request = json.loads(goal, object_pairs_hook=fields)
    if (
        not isinstance(request, dict)
        or set(request) != {"app", "path", "expect"}
        or not isinstance(request["path"], list)
        or len(request["path"]) > 100
    ):
        raise ValueError
    names = [request["app"], *request["path"], request["expect"]]
    if not all(isinstance(name, str) and name.strip() and len(name) <= 256 for name in names):
        raise ValueError
    return request


def read():
    line = sys.stdin.buffer.readline(16 * 1024 * 1024)
    if not line.endswith(b"\n"):
        raise ValueError
    return json.loads(line)


def decide(goal, view):
    """Resolve just one step. Only a missing or ambiguous label invites handoff."""
    path = goal["path"]
    if view["type"] != "view" or view["app"] != goal["app"] or view["remaining"] < len(path):
        raise ValueError
    label = path[0] if path else goal["expect"]
    matches = [row for row in view["targets"] if row["label"] == label]
    if len(matches) != 1:
        return None
    if not path:
        return {"type": "stop"}
    if not view["can_tap"] or matches[0]["text_only"]:
        raise ValueError
    return {"type": "tap", "revision": view["revision"], "target_id": matches[0]["target_id"]}


def follow(hello, receive, send):
    if hello["type"] != "hello" or hello["version"] != 1 or hello["video"]:
        raise ValueError
    goal = plan(hello["goal"])
    view = receive()
    while True:
        command = decide(goal, view)
        if not command:
            raise ValueError
        if command["type"] == "stop":
            if hello.get("more"):
                send({"type": "next", "view_id": view["view_id"]})
                return True
            send(command)
            return False
        send(dict(command, view_id=view["view_id"]))
        goal["path"].pop(0)
        view = receive()
        if view["effect"] != "changed":
            raise ValueError


if __name__ == "__main__":
    try:
        while follow(read(), read, lambda cmd: print(json.dumps(cmd), flush=True)):
            pass
    except (DriverError, ValueError, KeyError, TypeError, OSError, RecursionError):
        sys.exit(2)
