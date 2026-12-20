#!/usr/bin/env python3
"""Compatibility imports for existing Python consumers. The CLI runs in Rust."""
import json
import pathlib
import os
import select
import subprocess
import sys
import time


class DriverError(Exception):
    """A fixed diagnostic; never includes screen content or request arguments."""


class Session:
    """One MCP child and one owner. No request, including input, is retried."""

    def __init__(self, command=None, timeout=45):
        self.command = command or [str(pathlib.Path.home() / "Library/Application Support/Handkite/releases/current/handkite-mcp"),
                                   "--service"]
        self.timeout = timeout
        self.process = None
        self.buffer = bytearray()
        self.request_id = 0
        self.revision = None
        self.target_revision = None
        self.targets = []
        self.alert_revision = None
        self.alert = None
        self.poisoned = False
        self.control = False

    def __enter__(self):
        self.process = subprocess.Popen(self.command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        stderr=subprocess.DEVNULL, bufsize=0)
        os.set_blocking(self.process.stdin.fileno(), False)
        os.set_blocking(self.process.stdout.fileno(), False)
        try:
            self._rpc("initialize", {"protocolVersion": "2025-11-25", "capabilities": {},
                                     "clientInfo": {"name": "handkitectl", "version": "1"}})
            self._write({"jsonrpc": "2.0", "method": "notifications/initialized"}, time.monotonic() + self.timeout)
        except BaseException:
            self.close()
            raise
        return self

    def _write(self, frame, deadline):
        data = (json.dumps(frame, ensure_ascii=False, separators=(",", ":")) + "\n").encode("utf-8")
        if len(data) > 64 * 1024:
            raise DriverError("request_too_large")
        descriptor = self.process.stdin.fileno()
        while data:
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not select.select([], [descriptor], [], remaining)[1]:
                raise DriverError("mcp_write_timeout")
            try:
                written = os.write(descriptor, data)
            except BlockingIOError:
                continue
            if written <= 0:
                raise DriverError("mcp_write_failed")
            data = data[written:]

    def _read(self, deadline):
        descriptor = self.process.stdout.fileno()
        start = 0
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise DriverError("mcp_read_timeout")
            end = self.buffer.find(b"\n", start)
            if end >= 0:
                line = self.buffer[:end]
                del self.buffer[:end + 1]
                return json.loads(line)
            start = len(self.buffer)
            if not select.select([descriptor], [], [], remaining)[0]:
                raise DriverError("mcp_read_timeout")
            try:
                data = os.read(descriptor, 65536)
            except BlockingIOError:
                continue
            if not data:
                raise DriverError("mcp_eof")
            self.buffer.extend(data)
            if len(self.buffer) > 16 * 1024 * 1024:
                raise DriverError("mcp_frame_limit")

    def _rpc(self, method, params):
        if self.poisoned:
            raise DriverError("session_uncertain_close_without_replay")
        self.request_id += 1
        request_id = self.request_id
        deadline = time.monotonic() + self.timeout
        try:
            self._write({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params}, deadline)
            while True:
                message = self._read(deadline)
                if not isinstance(message, dict) or message.get("jsonrpc") != "2.0":
                    raise DriverError("mcp_protocol_failed")
                if "id" not in message and isinstance(message.get("method"), str):
                    continue
                if type(message.get("id")) is not int or message["id"] != request_id:
                    raise DriverError("mcp_reply_id_mismatch")
                error = message.get("error")
                if (method == "tools/call" and "result" not in message
                        and isinstance(error, dict) and type(error.get("code")) is int
                        and error["code"] == -32602 and isinstance(error.get("message"), str)):
                    # The local server rejects arguments before device dispatch.
                    # Preserve that proof; transport and other RPC errors remain uncertain.
                    payload = {"code": "InvalidArguments", "delivery": "not_sent"}
                    return {"isError": True, "structuredContent": payload,
                            "content": [{"type": "text", "text": json.dumps(payload)}]}
                if "error" in message or not isinstance(message.get("result"), dict):
                    raise DriverError("mcp_request_failed")
                return message["result"]
        except Exception:
            self.poisoned = True
            self.revision = None
            raise DriverError("mcp_exchange_uncertain_no_replay") from None

    def tools(self):
        return self._rpc("tools/list", {})

    def call(self, tool, arguments=None):
        if arguments is not None and not isinstance(arguments, dict):
            raise DriverError("invalid_arguments")
        args = dict(arguments or {})
        if not isinstance(tool, str) or not tool.startswith("handkite_"):
            raise DriverError("invalid_tool")
        if tool in {"handkite_observe_alert", "handkite_tap_alert"}:
            return self._call_alert(tool, args)
        self.alert_revision, self.alert = None, None
        target_action = tool in {"handkite_step", "handkite_tap_element", "handkite_text_element"}
        action = tool not in {"handkite_status", "handkite_observe", "handkite_acquire_control", "handkite_release_control"}
        if action:
            if not self.control:
                raise DriverError("explicit_acquire_required")
            if "expected_revision" not in args:
                if self.revision is None:
                    raise DriverError("observe_required")
                args["expected_revision"] = self.revision
        if (action and not target_action) or tool == "handkite_observe":
            if not args or action and "response" not in args:
                options = {"tree_format": "elements" if self.control else "outline", "image": "omit"}
                if self.revision is not None:
                    options["since_revision"] = self.revision
                if action:
                    args["response"] = options
                else:
                    args.update(options)
        if tool == "handkite_observe" and args.get("targets") and self.target_revision is not None:
            args.setdefault("since_revision", self.target_revision)
        started = time.monotonic()
        result = self._rpc("tools/call", {"name": tool, "arguments": args})
        elapsed_ms = round((time.monotonic() - started) * 1000)
        if action or tool == "handkite_observe":
            self.revision = None
        if result.get("isError"):
            # Refusals and uncertain effects need a new explicit observation/decision.
            self.revision = None
            self.target_revision, self.targets = None, []
            payload = result.get("structuredContent")
            if isinstance(payload, dict) and payload.get("code") == "InvalidLease":
                self.control = False
        else:
            payload = result.get("structuredContent")
            if payload is None:
                content = result.get("content", [])
                if content and content[0].get("type") == "text":
                    try:
                        payload = json.loads(content[0]["text"])
                    except (ValueError, TypeError):
                        payload = None
            if isinstance(payload, dict):
                if payload.get("control") == "acquired":
                    self.control = True
                elif payload.get("control") == "released":
                    self.control = False
                observation = payload.get("observation", payload)
                meta = observation.get("metadata", {}) if isinstance(observation, dict) else {}
                if action and not meta:
                    meta = payload.get("after") or {}
                revision = meta.get("revision", payload.get("revision")) if isinstance(meta, dict) else payload.get("revision")
                if type(revision) is int and revision >= 0:
                    self.revision = revision
                    if payload.get("target_only"):
                        self._target_update(payload, revision)
                elif action or tool == "handkite_observe":
                    self.revision = None
                if payload.get("revision_scope") == "read_only" or (isinstance(meta, dict) and meta.get("revision_scope") == "read_only"):
                    self.control = False
                    self.revision, self.target_revision, self.targets = None, None, []
                if payload.get("revision_scope") == "navigation" or (isinstance(meta, dict) and meta.get("revision_scope") == "navigation"):
                    self.target_revision, self.targets = None, []
                if action and not target_action or tool in {"handkite_acquire_control", "handkite_release_control"}:
                    self.target_revision, self.targets = None, []
        return {"elapsed_ms": elapsed_ms, "result": result}

    def _call_alert(self, tool, args):
        """A separate revision namespace; never supplies ordinary input defaults."""
        previous = self.alert_revision
        self.alert_revision, self.alert = None, None
        self.revision, self.target_revision, self.targets = None, None, []
        if tool == "handkite_tap_alert":
            if not self.control:
                raise DriverError("explicit_acquire_required")
            if "expected_revision" not in args:
                if previous is None:
                    raise DriverError("observe_alert_required")
                args["expected_revision"] = previous
        started = time.monotonic()
        result = self._rpc("tools/call", {"name": tool, "arguments": args})
        payload = result.get("structuredContent")
        if payload is None:
            content = result.get("content", [])
            if content and content[0].get("type") == "text":
                try:
                    payload = json.loads(content[0]["text"])
                except (ValueError, TypeError):
                    payload = None
        if not result.get("isError") and tool == "handkite_observe_alert" and isinstance(payload, dict):
            revision, alert = payload.get("revision"), payload.get("alert")
            if payload.get("revision_scope") == "alert" and type(revision) is int and revision >= 0 and isinstance(alert, dict):
                self.alert_revision, self.alert = revision, alert
        if isinstance(payload, dict) and payload.get("code") == "InvalidLease":
            self.control = False
        return {"elapsed_ms": round((time.monotonic() - started) * 1000), "result": result}

    def _target_update(self, payload, revision):
        rows = payload.get("targets")
        if rows is None:
            delta = payload.get("targets_delta")
            if not isinstance(delta, dict) or delta.get("base_revision") != self.target_revision:
                self.target_revision, self.targets, self.revision = None, [], None
                raise DriverError("target_delta_baseline_lost")
            inventory = {row["target_id"]: row for row in self.targets}
            try:
                for target in delta["removed"]:
                    del inventory[target]
                for row in delta["changed"]:
                    if row["target_id"] not in inventory:
                        raise KeyError("target")
                    inventory[row["target_id"]] = row
                for row in delta["added"]:
                    if row["target_id"] in inventory:
                        raise KeyError("target")
                    inventory[row["target_id"]] = row
                rows = list(inventory.values())
            except (KeyError, TypeError):
                self.target_revision, self.targets, self.revision = None, [], None
                raise DriverError("invalid_target_delta") from None
        if not isinstance(rows, list) or len(rows) > 2048:
            self.target_revision, self.targets, self.revision = None, [], None
            raise DriverError("invalid_target_inventory")
        self.targets, self.target_revision = rows, revision

    def observe_targets(self):
        """Opt in to native one-use handles, distinct from presentation eN IDs."""
        return self.call("handkite_observe", {"targets": True, "tree_format": "elements", "image": "omit"})

    def step(self, target_id, *, image="omit"):
        """Tap once with the current target revision and read the correlated result."""
        if self.target_revision is None or self.revision != self.target_revision:
            raise DriverError("observe_targets_required")
        return self.call("handkite_step", {"target_id": target_id, "response": {"image": image}})

    def observe_notes_delete_proof(self, creation, deletion):
        """One read-only outcome check; never searches, taps, or retries.

        The caller must already be in the exact-marker Notes search scope.
        Missing backend ownership/paired-search provenance returns unknown;
        a full tree alone does not prove that a note was deleted.
        """
        from notes_delete_proof import qualify_delete
        if self.poisoned:
            raise DriverError("session_uncertain_close_without_replay")
        # Request full producer evidence rather than a delta against old handles.
        # This is not a fresh-native claim: the qualifier also needs producer
        # provenance that rules out cached or viewport-only evidence.
        self.target_revision, self.targets = None, []
        observed = self.call("handkite_observe", {"targets": True, "tree_format": "full", "image": "omit"})
        return qualify_delete(creation, deletion, observed)

    def close(self):
        if self.process is None:
            return
        # Closing stdin lets the MCP server release its own lease, even after an
        # uncertain action. Never send another input or start another process.
        try:
            self.process.stdin.close()
        except (OSError, ValueError):
            pass
        try:
            self.process.wait(timeout=3)
        except subprocess.TimeoutExpired:
            self.process.terminate()
            try:
                self.process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                self.process.kill()
                try:
                    self.process.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    raise DriverError("mcp_cleanup_unproven") from None
        self.process.stdout.close()
        self.process = None

    def __exit__(self, *_):
        self.close()


def exec_cli(mode):
    """Preserve the old script paths while handing the full session to Rust."""
    args = sys.argv[1:]
    directory = pathlib.Path.home() / "Library/Application Support/Handkite/releases/current"
    boundary = "--agent" if mode == "live" else "--"
    for i, flag in enumerate(args):
        if flag == boundary:
            break
        if flag == "--bin-dir":
            if i + 1 == len(args):
                sys.exit("handkitectl: missing binary directory")
            directory = pathlib.Path(args[i + 1]).resolve()
            del args[i:i + 2]
            break
    binary = directory / "handkitectl"
    try:
        os.execv(binary, [str(binary), mode, *args])
    except OSError:
        print("handkitectl: install the Rust CLI or pass --bin-dir DIR", file=sys.stderr)
        sys.exit(2)


if __name__ == "__main__":
    exec_cli("client")
