"""One lease and one bounded stream of proposals, with no model-specific code."""

import json
import re

from handkitectl import DriverError


def fields(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise DriverError("duplicate_field")
    return result


def proposal(line):
    if len(line) > 8192 or not line.endswith(b"\n"):
        raise DriverError("incomplete_or_oversized_command")
    try:
        value = json.loads(line.decode(), object_pairs_hook=fields)
    except (ValueError, RecursionError):
        raise DriverError("invalid_command") from None
    if not isinstance(value, dict):
        raise DriverError("invalid_command")
    return value


class LiveSession:
    """Keep proposals separate from Handkite's authoritative session state."""

    def __init__(self, phone, *, allow_taps=False, limit=12, status_only=False):
        if type(limit) is not int or not 1 <= limit <= 100:
            raise DriverError("invalid_step_limit")
        self.phone = phone
        self.allow_taps = allow_taps
        self.remaining = limit
        self.device = None
        self.revision = None
        self.targets = set()
        self.native_app = None
        self.status_only = status_only
        self.runner = False

    def start(self, *, video=False, local_first=False):
        if self.device is not None:
            raise DriverError("already_started")
        tools = {t["name"] for t in self.phone.tools()["tools"]}
        if tools == {"handkite_status", "handkite_observe"}:
            if self.allow_taps or video or local_first:
                raise DriverError("runner_read_only")
            self.runner = True
            return self._runner_view(status=self.status_only)
        if self.status_only:
            raise DriverError("runner_required")
        if "handkite_observe" not in tools:
            raise DriverError("observation_unavailable")
        if self.allow_taps:
            if "handkite_step" not in tools:
                raise DriverError("step_unavailable")
            self.phone.call("handkite_acquire_control")
            if not self.phone.control:
                raise DriverError("acquire_failed")
        return self._view(self.phone.observe_targets())

    def _runner_view(self, after=None, *, status=False):
        if status:
            reply = self.phone.call("handkite_status")
        else:
            reply = self.phone.call("handkite_observe", {"tree_format": "outline", "image": "omit"})
        result = reply["result"]
        if result.get("isError"):
            raise DriverError("runner_read_refused")
        payload = json.loads(result["content"][0]["text"])
        meta = payload if status else payload["metadata"]
        device, app = meta["device"], meta["state"]["foreground_app"]
        revision = meta["revision"]
        if (
            payload.get("backend") != "native"
            or payload.get("revision_scope") != "read_only"
            or payload.get("allowed_actions") != []
            or not device
            or self.device not in (None, device)
            or (app is None and not status)
            or (
                app is not None
                and (not isinstance(app, str) or not app or self.native_app not in (None, app))
            )
            or type(revision) is not int
            or revision < 0
            or self.phone.revision is not None
            or self.phone.control
            or (after is not None and revision <= after)
            or (not status and not isinstance(payload.get("accessibility_tree"), str))
        ):
            raise DriverError("runner_view_mismatch")
        self.device, self.native_app, self.revision = device, app or self.native_app, revision
        view = {
            "type": "view",
            "revision": revision,
            "app": app,
            "backend": "native",
            "targets": [],
            "can_tap": False,
            "remaining": self.remaining,
            "effect": None,
            "elapsed_ms": reply["elapsed_ms"],
        }
        if status:
            view["foreground"] = app is not None
        else:
            view.update(accessibility_tree=payload["accessibility_tree"], tree_format=payload["tree_format"])
        return view

    def _view(self, reply, *, tapped=False, after=None):
        result = reply["result"]
        payload = result.get("structuredContent") or {}
        if tapped:
            if payload.get("receipt", {}).get("accepted") is not True:
                raise DriverError("tap_not_confirmed_no_replay")
            if payload.get("effect") != "changed":
                raise DriverError("effect_unresolved_no_replay")
        if result.get("isError") or payload.get("target_only") is not True:
            raise DriverError("target_view_unavailable")
        meta = payload.get("observation", payload).get("metadata", {})
        state = meta.get("state", {})
        device = meta.get("device")
        revision = self.phone.target_revision
        if (
            not isinstance(device, str)
            or not device
            or self.device not in (None, device)
            or state.get("lock") != "unlocked"
            or state.get("wda_ready") is not True
            or not state.get("foreground_app")
            or type(revision) is not int
            or (after is not None and revision <= after)
            or revision != self.phone.revision
            or revision != meta.get("revision")
        ):
            raise DriverError("view_mismatch")
        self.device = device
        rows = []
        for target in self.phone.targets:
            key = target["target_id"]
            if not re.fullmatch(r"t_[0-9a-f]{32}", key) or key in self.targets:
                raise DriverError("invalid_target_inventory")
            self.targets.add(key)
            rows.append({k: target[k] for k in ("target_id", "kind", "label", "rect", "text_only")})
        if payload.get("target_actionable") is not True:
            self.targets.clear()
        else:
            self.targets.difference_update(row["target_id"] for row in rows if row["text_only"])
        self.revision = revision
        return {
            "type": "view",
            "revision": revision,
            "app": state["foreground_app"],
            "targets": rows,
            "can_tap": self.allow_taps and bool(self.targets),
            "remaining": self.remaining,
            "effect": payload.get("effect"),
            "elapsed_ms": reply["elapsed_ms"],
        }

    def advance(self, command):
        """Consume one view. Neither a refresh nor an input can reuse it."""
        revision = command.get("revision")
        if type(revision) is not int or revision != self.revision:
            raise DriverError("stale_view")
        if self.remaining == 0:
            raise DriverError("step_limit")
        refresh = command == {"type": "refresh", "revision": revision}
        status = self.runner and command == {"type": "status", "revision": revision}
        if not (refresh or status) and (
            not self.allow_taps
            or command.get("type") != "tap"
            or set(command) != {"type", "revision", "target_id"}
            or not isinstance(command["target_id"], str)
            or command["target_id"] not in self.targets
        ):
            raise DriverError("tap_refused")
        self.revision = None
        self.targets.clear()
        self.remaining -= 1
        if self.runner:
            return self._runner_view(after=revision, status=status or self.status_only)
        if refresh:
            return self._view(self.phone.observe_targets(), after=revision)
        return self._view(self.phone.step(command["target_id"]), tapped=True, after=revision)
