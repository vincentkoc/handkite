"""Invented templates and receipts only; no observed iOS identifiers or calls."""
import copy
import unittest

from app_switcher_fixture import SPRINGBOARD, VERSION, evaluate_fixture


APP = "com.apple.mobiletimer"


def proof(app=APP, pid=100, start=100, revision=1, authority="full"):
    return {"binding": {"device": "fixture-device", "session": "fixture-session",
                        "owner": "fixture-owner", "runner": "fixture-runner"},
            "app": app, "native_app": app, "native_pid": pid, "source_pid": pid,
            "viewport": [0, 0, 390, 844], "window": [start, start + 50],
            "revision": revision, "authority": authority, "restored": True,
            "native_before": "unlocked", "native_after": "unlocked",
            "source": "fresh_complete", "display_matches": True, "images_match": True,
            "exclusions": {k: False for k in ("lock", "auth", "secure", "sheet", "notification_centre")}}


def semantics(kind):
    frame = {"kind": kind, "switcher_containers": int(kind == "switcher"),
             "home_grids": int(kind == "home"), "card_count": 2 if kind == "switcher" else 0}
    return {"template": VERSION, "before": frame, "after": frame.copy()}


def ack(action, correlation, at):
    return {"action": action, "correlation": correlation, "accepted": True,
            "delivery": "acknowledged", "effect": "unconfirmed", "at_ms": at}


def fixture():
    gesture = {"from": [195, 840], "to": [195, 422], "duration_ms": 1200, "end_hold_ms": 400}
    return {"version": VERSION, "primitive": "hypothetically_qualified_pr40",
            "initial": proof(), "now_ms": 200, "gesture": gesture,
            "events": [
                {"kind": "open_attempt", "proof": proof(), "now_ms": 250,
                 "gesture": copy.deepcopy(gesture), "ack": ack("swipe_with_hold", "open-1", 2000)},
                {"kind": "surface", "proof": proof(SPRINGBOARD, 200, 2100, 2, "read_only"),
                 "now_ms": 2200, "semantics": semantics("switcher")},
                {"kind": "return_attempt", "proof": proof(SPRINGBOARD, 200, 2300, 3, "navigation"),
                 "lease": {"binding": proof()["binding"], "active": True,
                           "acquired_ms": 2280, "expires_ms": 5280},
                 "now_ms": 2400, "destination": APP, "semantics": semantics("switcher"),
                 "ack": ack("launch_app", "return-1", 2500)},
                {"kind": "destination", "proof": proof(APP, 100, 2600, 4, "read_only"),
                 "now_ms": 2700, "semantics": semantics("app")}]}


class SwitcherFixtureTests(unittest.TestCase):
    def test_hypothetical_return_preserves_unconfirmed_effects_without_authority(self):
        trace = fixture();before = copy.deepcopy(trace)
        result = evaluate_fixture(trace)
        self.assertEqual(result, {"synthetic_only": True, "outcome": "returned",
                         "reason": "synthetic_trace_only", "open_attempts": 1,
                         "return_attempts": 1, "observations": 1, "opening_effect": "unconfirmed",
                         "return_effect": "unconfirmed", "surface": "switcher"})
        self.assertEqual(trace, before)
        self.assertNotIn("target", result)

    def test_unqualified_primitive_version_or_caller_extension_never_opens(self):
        for field, value in (("primitive", "pr40_live_unqualified"), ("version", "synthetic-app-switcher-v1"),
                             ("complete", True)):
            trace = fixture();trace[field] = value
            self.assertEqual(evaluate_fixture(trace)["open_attempts"], 0)

    def test_opening_still_clock_is_not_switcher_or_stranding(self):
        trace = fixture();trace["events"] = trace["events"][:2]
        trace["events"][1].update(proof=proof(APP, 100, 2100, 2, "read_only"), semantics=semantics("app"))
        result = evaluate_fixture(trace)
        self.assertEqual(result["outcome"], "not_observed")
        self.assertEqual(result["surface"], "app")
        self.assertEqual(result["return_attempts"], 0)
        self.assertEqual(result["opening_effect"], "unconfirmed")

    def test_positive_home_can_return_without_qualifying_switcher(self):
        trace = fixture()
        for i in (1, 2):
            trace["events"][i]["semantics"] = semantics("home")
        self.assertEqual(evaluate_fixture(trace)["outcome"], "returned_without_switcher")

    def test_bundle_only_home_changed_does_not_prove_dismissal(self):
        trace = fixture();event = trace["events"][2]
        event["ack"].update(action="home", effect="changed")
        self.assertEqual(evaluate_fixture(trace)["reason"], "ack_binding_unknown")
        trace = fixture();trace["events"][3].update(
            proof=proof(SPRINGBOARD, 200, 2600, 4, "read_only"), semantics=semantics("home"))
        self.assertEqual(evaluate_fixture(trace)["reason"], "destination_unproved")

    def test_native_pid_bundle_and_source_identity_are_required(self):
        for field, value in (("native_pid", 0), ("native_pid", True), ("source_pid", 101),
                             ("native_app", "com.example.lookalike")):
            for index in (0, 1, 2, 3):
                trace = fixture();trace["events"][index]["proof"][field] = value
                with self.subTest(index=index, field=field):
                    self.assertEqual(evaluate_fixture(trace)["outcome"], "unproved")

    def test_owner_session_runner_device_replacements_refuse(self):
        for field in ("owner", "session", "runner", "device"):
            for index in (0, 1, 2, 3):
                trace = fixture();trace["events"][index]["proof"]["binding"][field] = "replacement"
                with self.subTest(index=index, field=field):
                    self.assertEqual(evaluate_fixture(trace)["outcome"], "unproved")

    def test_geometry_invalid_outside_changed_or_hold_rebound_refuses(self):
        for rect in ([0, 0, 0, 844], [0, 0, float("nan"), 844],
                     [1e308, 0, 1e308, 844], [-1, 0, 390, 844]):
            trace = fixture();trace["initial"]["viewport"] = rect
            self.assertEqual(evaluate_fixture(trace)["open_attempts"], 0)
        for field, value in (("from", [195, 844]), ("from", [195, 422]),
                             ("to", [0, 422]), ("end_hold_ms", 0), ("end_hold_ms", 4000)):
            trace = fixture();trace["gesture"][field] = value
            self.assertEqual(evaluate_fixture(trace)["open_attempts"], 0)
        trace = fixture();trace["events"][0]["gesture"]["end_hold_ms"] = 500
        self.assertEqual(evaluate_fixture(trace)["reason"], "prepared_input_changed")
        trace = fixture();trace["events"][2]["proof"]["viewport"][2] = 400
        self.assertEqual(evaluate_fixture(trace)["return_attempts"], 0)

    def test_open_attempt_revalidates_numerically_equal_gesture_fields(self):
        for key in ("duration_ms", "end_hold_ms"):
            for original, changed in [(1, True), (400, 400.0)]:
                trace = fixture()
                trace["gesture"][key] = original
                trace["events"][0]["gesture"][key] = changed
                with self.subTest(key=key, changed=changed):
                    result = evaluate_fixture(trace)
                    self.assertEqual(result["reason"], "gesture_duration_unproved")
                    self.assertEqual((result["open_attempts"], result["return_attempts"]), (0, 0))
        trace = fixture()
        for p in [trace["initial"], trace["events"][0]["proof"]]:
            p["viewport"][2] = 2
        for key in ("from", "to"):
            trace["gesture"][key][0] = 1
            trace["events"][0]["gesture"][key][0] = True
        self.assertEqual(evaluate_fixture(trace)["reason"], "gesture_outside_viewport")

    def test_original_window_not_renewed_and_new_return_authority_required(self):
        trace = fixture();trace["events"][0]["now_ms"] = 5150
        self.assertEqual(evaluate_fixture(trace)["open_attempts"], 0)
        trace = fixture();trace["events"][0]["proof"]["window"] = [200, 240]
        self.assertEqual(evaluate_fixture(trace)["reason"], "prepared_input_changed")
        for field, value in (("revision", 2), ("authority", "read_only"), ("window", [2000, 2400])):
            trace = fixture();trace["events"][2]["proof"][field] = value
            self.assertEqual(evaluate_fixture(trace)["return_attempts"], 0)

    def test_return_requires_a_fresh_live_lease_before_consumption(self):
        trace = fixture()
        trace["events"][2].pop("lease", None)
        result = evaluate_fixture(trace)
        self.assertEqual(result["return_attempts"], 0)
        self.assertEqual(result["outcome"], "unproved")
        for field, value in (("active", False), ("active", 1), ("acquired_ms", 2200),
                             ("acquired_ms", 2401), ("expires_ms", 2400),
                             ("expires_ms", True), ("expires_ms", 302281)):
            trace = fixture()
            trace["events"][2]["lease"][field] = value
            with self.subTest(field=field, value=value):
                result = evaluate_fixture(trace)
                self.assertEqual(result["reason"], "return_lease_unproved")
                self.assertEqual(result["return_attempts"], 0)
        for field in ("device", "session", "owner", "runner"):
            trace = fixture()
            trace["events"][2]["lease"]["binding"][field] = "replacement"
            result = evaluate_fixture(trace)
            self.assertEqual(result["reason"], "return_lease_unproved")
            self.assertEqual(result["return_attempts"], 0)
        trace = fixture()
        trace["events"][2]["lease"].update(acquired_ms=2400, expires_ms=302400)
        self.assertEqual(evaluate_fixture(trace)["outcome"], "returned")

    def test_global_exclusions_native_lock_cache_and_frame_uncertainty_refuse(self):
        for index in (0, 1, 2, 3):
            for exclusion in ("lock", "auth", "secure", "sheet", "notification_centre"):
                for value in (True, None):
                    trace = fixture();trace["events"][index]["proof"]["exclusions"][exclusion] = value
                    self.assertEqual(evaluate_fixture(trace)["outcome"], "unproved")
            for field, value in (("native_before", "unknown"), ("native_after", "locked"),
                                 ("source", "cached"), ("source", "truncated"),
                                 ("display_matches", None), ("images_match", False)):
                trace = fixture();trace["events"][index]["proof"][field] = value
                self.assertEqual(evaluate_fixture(trace)["outcome"], "unproved")

    def test_restoration_failure_wins_and_prevents_next_input(self):
        for index in (0, 1, 2):
            trace = fixture();p = trace["events"][index]["proof"]
            p.update(restored=False, native_after="locked", source="cached")
            result = evaluate_fixture(trace)
            self.assertEqual(result["reason"], "restoration_unproved")
            self.assertEqual(result["return_attempts"], 0)

    def test_replaced_process_or_ambiguous_surface_is_not_accepted(self):
        trace = fixture();trace["events"][2]["proof"].update(native_pid=201, source_pid=201)
        self.assertEqual(evaluate_fixture(trace)["reason"], "app_replaced")
        for field, value in (("switcher_containers", 2), ("home_grids", 1), ("kind", "unknown")):
            trace = fixture()
            for side in ("before", "after"):
                trace["events"][1]["semantics"][side][field] = value
            self.assertEqual(evaluate_fixture(trace)["return_attempts"], 0)
        trace = fixture();trace["events"][1]["semantics"]["after"]["card_count"] = 3
        self.assertEqual(evaluate_fixture(trace)["reason"], "surface_pair_changed")

    def test_lost_ack_mismatch_and_unknown_delivery_never_replay(self):
        for index in (0, 2):
            for field, value in (("accepted", None), ("accepted", 1), ("delivery", "unknown"),
                                 ("delivery", "not_sent"), ("correlation", "other-attempt")):
                trace = fixture();trace["events"][index]["ack"][field] = value
                result = evaluate_fixture(trace)
                self.assertEqual(result["outcome"], "unproved")
                self.assertEqual(result["open_attempts"], 1)
                self.assertEqual(result["return_attempts"], int(index == 2))

    def test_at_most_one_open_and_return_and_no_card_actions(self):
        trace = fixture();trace["events"].insert(1, copy.deepcopy(trace["events"][0]))
        result = evaluate_fixture(trace)
        self.assertEqual(result["reason"], "opening_replay_forbidden")
        self.assertEqual(result["open_attempts"], 1)
        trace = fixture();trace["events"].insert(3, copy.deepcopy(trace["events"][2]))
        result = evaluate_fixture(trace)
        self.assertEqual(result["reason"], "return_replay_forbidden")
        self.assertEqual(result["return_attempts"], 1)
        for action in ("card_tap", "card_close", "force_quit", "text", "home"):
            trace = fixture();trace["events"].insert(2, {"kind": action})
            self.assertEqual(evaluate_fixture(trace)["reason"], "unsupported_event")

    def test_read_only_observations_are_bounded_and_cannot_precede_ack(self):
        trace = fixture();event = copy.deepcopy(trace["events"][1])
        trace["events"][1:2] = [event, copy.deepcopy(event), copy.deepcopy(event)]
        for i in (1, 2, 3):
            start = 2100 + (i - 1) * 100
            trace["events"][i].update(proof=proof(SPRINGBOARD, 200, start, i + 1, "read_only"),
                                      now_ms=start + 60)
        self.assertEqual(evaluate_fixture(trace)["observations"], 2)
        self.assertEqual(evaluate_fixture(trace)["reason"], "observation_order_unproved")
        trace = fixture();trace["events"][1]["proof"]["window"] = [1950, 2100]
        self.assertEqual(evaluate_fixture(trace)["reason"], "observation_precedes_action")
        for index, revision in ((1, 1), (3, 3)):
            trace = fixture();trace["events"][index]["proof"]["revision"] = revision
            self.assertEqual(evaluate_fixture(trace)["reason"], "observation_revision_reused")

    def test_replayed_windows_cannot_supply_return_authority(self):
        trace = fixture()
        trace["now_ms"] = 300
        self.assertEqual(evaluate_fixture(trace)["open_attempts"], 0)
        for start, now in ((2001, 2060), (2100, 2250), (2151, 2201)):
            trace = fixture()
            second = copy.deepcopy(trace["events"][1])
            second.update(proof=proof(SPRINGBOARD, 200, start, 5, "read_only"), now_ms=now)
            trace["events"].insert(2, second)
            with self.subTest(start=start, now=now):
                result = evaluate_fixture(trace)
                self.assertEqual(result["outcome"], "unproved")
                self.assertEqual(result["return_attempts"], 0)
        trace = fixture()
        trace["events"][1]["now_ms"] = 2350
        self.assertEqual(evaluate_fixture(trace)["return_attempts"], 0)

    def test_second_fresh_read_can_resolve_the_surface(self):
        trace = fixture()
        second = copy.deepcopy(trace["events"][1])
        trace["events"][1]["semantics"] = semantics("home")
        second.update(proof=proof(SPRINGBOARD, 200, 2210, 3, "read_only"), now_ms=2270)
        trace["events"][2]["proof"]["revision"] = 4
        trace["events"][3]["proof"]["revision"] = 5
        trace["events"].insert(2, second)
        result = evaluate_fixture(trace)
        self.assertEqual(result["observations"], 2)
        self.assertEqual(result["outcome"], "returned")
        trace["events"][3]["lease"]["acquired_ms"] = 2250
        self.assertEqual(evaluate_fixture(trace)["return_attempts"], 0)

    def test_return_requires_the_observed_surface_and_two_typed_frames(self):
        for first, second in (("switcher", "home"), ("home", "switcher")):
            trace = fixture()
            trace["events"][1]["semantics"] = semantics(first)
            trace["events"][2]["semantics"] = semantics(second)
            self.assertEqual(evaluate_fixture(trace)["return_attempts"], 0)
        for index in (1, 2, 3):
            for field, value in (("home_grids", False), ("switcher_containers", True),
                                 ("card_count", 2.0)):
                trace = fixture()
                trace["events"][index]["semantics"]["after"][field] = value
                with self.subTest(index=index, field=field):
                    self.assertEqual(evaluate_fixture(trace)["outcome"], "unproved")


if __name__ == "__main__":
    unittest.main()
