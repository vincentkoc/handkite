import json
import unittest

from handkitectl import DriverError
from live_session import LiveSession, proposal
from test_handkitectl import Fake, result

TARGET = "t_" + "a" * 32
TAP = {"type": "tap", "revision": 7, "target_id": TARGET}


def view(revision=7, *, device="phone", lock="unlocked", text_only=False, effect=None):
    target = {
        "target_id": TARGET,
        "label": "Add",
        "rect": [1, 2, 3, 4],
        "kind": "Button",
        "text_only": text_only,
        "value": "private",
    }
    payload = {
        "revision": revision,
        "target_only": True,
        "target_actionable": True,
        "targets": [target],
        "metadata": {
            "revision": revision,
            "device": device,
            "state": {"lock": lock, "foreground_app": "example.app", "wda_ready": True},
        },
    }
    if effect:
        payload.update({"receipt": {"accepted": True, "action_kind": "tap_element"}, "effect": effect})
    return {"structuredContent": payload}


def controlled(*replies):
    tools = {"tools": [{"name": "handkite_observe"}, {"name": "handkite_step"}]}
    phone = Fake([tools, result({"control": "acquired"}), *replies])
    return LiveSession(phone, allow_taps=True, limit=1)


class LiveTests(unittest.TestCase):
    def test_status_only_never_captures_even_across_refreshes(self):
        tools = {"tools": [{"name": "handkite_status"}, {"name": "handkite_observe"}]}

        def status(app, revision):
            return result(
                {
                    "backend": "native",
                    "revision_scope": "read_only",
                    "allowed_actions": [],
                    "revision": revision,
                    "device": "phone",
                    "state": {"foreground_app": app},
                }
            )

        phone = Fake([tools, status(None, 1), status("example.app", 2), status("other.app", 3)])
        live = LiveSession(phone, status_only=True)
        self.assertFalse(live.start()["foreground"])
        self.assertTrue(live.advance({"type": "refresh", "revision": 1})["foreground"])
        with self.assertRaisesRegex(DriverError, "runner_view_mismatch"):
            live.advance({"type": "status", "revision": 2})
        self.assertEqual([p["name"] for _, p in phone.calls[1:]], ["handkite_status"] * 3)

    def test_one_rpc_for_a_step_and_bounded_read_only_projection(self):
        live = controlled(view(), view(8, effect="changed"))
        state = live.start()
        self.assertNotIn("private", json.dumps(state))
        self.assertNotIn("phone", json.dumps(state))
        self.assertEqual(live.advance(TAP)["revision"], 8)
        with self.assertRaisesRegex(DriverError, "step_limit"):
            live.advance(dict(TAP, revision=8))
        self.assertEqual(
            [params.get("name") for _, params in live.phone.calls],
            [None, "handkite_acquire_control", "handkite_observe", "handkite_step"],
        )

    def test_read_only_never_acquires_or_dispatches(self):
        tools = {"tools": [{"name": "handkite_observe"}, {"name": "handkite_observe_alert"}]}
        live = LiveSession(Fake([tools, view(), view(8)]))
        self.assertFalse(live.start()["can_tap"])
        with self.assertRaises(DriverError):
            live.advance(TAP)
        self.assertEqual(live.advance({"type": "refresh", "revision": 7})["revision"], 8)
        self.assertEqual([p["name"] for _, p in live.phone.calls[1:]], ["handkite_observe"] * 2)

    def test_runner_refuses_input_video_and_target_paths_before_reading(self):
        for taps, video, local in [(True, False, False), (False, True, False), (False, False, True)]:
            phone = Fake([{"tools": [{"name": "handkite_status"}, {"name": "handkite_observe"}]}])
            with self.assertRaisesRegex(DriverError, "runner_read_only"):
                LiveSession(phone, allow_taps=taps).start(video=video, local_first=local)
            self.assertEqual(phone.calls, [("tools/list", {})])

    def test_stale_unknown_or_ambiguous_commands_never_enter_mcp(self):
        for command in [
            dict(TAP, revision=True),
            dict(TAP, revision=6),
            dict(TAP, target_id="e1"),
            dict(TAP, x=1),
            dict(TAP, type="text"),
            dict(TAP, type="refresh"),
        ]:
            live = controlled(view())
            live.start()
            with self.assertRaises(DriverError):
                live.advance(command)
        live = controlled(view(text_only=True))
        self.assertFalse(live.start()["can_tap"])
        with self.assertRaises(DriverError):
            live.advance(TAP)

    def test_failure_spends_the_view(self):
        for second in [
            view(7, effect="changed"),
            view(8, device="other", effect="changed"),
            view(8, lock="locked", effect="changed"),
            view(8, effect="unconfirmed"),
            view(8, effect="pending"),
            result({}, error=True),
        ]:
            live = controlled(view(), second)
            live.start()
            with self.assertRaises(DriverError):
                live.advance(TAP)
            with self.assertRaisesRegex(DriverError, "stale_view"):
                live.advance(TAP)
            self.assertEqual(len(live.phone.calls), 4)

    def test_only_complete_bounded_unique_json_objects(self):
        for line in [b"{}", b"[]\n", b'{"type":"tap","type":"stop"}\n', b" " * 8192 + b"{}\n"]:
            with self.assertRaises(DriverError):
                proposal(line)
        self.assertEqual(proposal(b'{"type":"stop"}\n'), {"type": "stop"})
