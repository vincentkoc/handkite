"""Synthetic App Switcher contract v2 for offline fixtures.

This pure reducer models proposed proof ordering. It has no driver, transport,
native query, action handles or dispatch callback. Its positive surface template
is invented for tests; no runtime may use these booleans as authority.
"""
import math


SPRINGBOARD = "com.apple.springboard"
VERSION = "synthetic-app-switcher-v2"


class _Refused(Exception):
    pass


def _need(condition, reason):
    if not condition:
        raise _Refused(reason)


def _object(value, keys):
    _need(type(value) is dict and set(value) == set(keys), "shape_unknown")


def _integer(value):
    return type(value) is int and 0 <= value <= 2**53 - 1


def _rect(value):
    _need(type(value) is list and len(value) == 4
          and all(type(v) in (int, float) and math.isfinite(v) for v in value),
          "geometry_unknown")
    x, y, width, height = value
    _need(x >= 0 and y >= 0 and width > 0 and height > 0
          and math.isfinite(x + width) and math.isfinite(y + height), "geometry_unknown")
    return x, y, width, height


def _proof(value, now, *, after=None):
    _object(value, ("binding", "app", "native_app", "native_pid", "source_pid",
                    "viewport", "window", "revision", "authority", "restored",
                    "native_before", "native_after", "source", "display_matches",
                    "images_match", "exclusions"))
    # Restoration uncertainty wins even when another proof also fails.
    _need(value["restored"] is True, "restoration_unproved")
    binding = value["binding"]
    _object(binding, ("device", "session", "owner", "runner"))
    _need(all(type(v) is str and 0 < len(v) <= 128 for v in binding.values()),
          "binding_unknown")
    _need(type(value["app"]) is str and bool(value["app"])
          and value["app"] == value["native_app"]
          and _integer(value["native_pid"]) and value["native_pid"] > 0
          and type(value["source_pid"]) is int
          and value["source_pid"] == value["native_pid"], "app_identity_unproved")
    _rect(value["viewport"])
    window = value["window"]
    _need(type(window) is list and len(window) == 2
          and all(_integer(v) for v in window) and _integer(now)
          and window[0] <= window[1] <= now
          and window[1] - window[0] <= 5000 and now - window[1] < 5000,
          "window_expired_or_unknown")
    _need(after is None or window[0] > after, "observation_precedes_action")
    _need(_integer(value["revision"]) and value["authority"] in ("full", "navigation", "read_only")
          and value["native_before"] == value["native_after"] == "unlocked"
          and value["source"] == "fresh_complete"
          and value["display_matches"] is True and value["images_match"] is True,
          "guards_unproved")
    _object(value["exclusions"], ("lock", "auth", "secure", "sheet", "notification_centre"))
    _need(all(v is False for v in value["exclusions"].values()), "excluded_context")


def _same_context(value, prior):
    _need(value["binding"] == prior["binding"], "binding_changed")
    _need(value["viewport"] == prior["viewport"], "display_changed")
    _need((value["app"], value["native_pid"]) == (prior["app"], prior["native_pid"]),
          "app_replaced")


def _return_lease(lease, binding, observed_at, now):
    # Model the controller's owner and 300-second TTL checks without any token.
    _object(lease, ("binding", "active", "acquired_ms", "expires_ms"))
    start, end = lease["acquired_ms"], lease["expires_ms"]
    _need(lease["binding"] == binding and lease["active"] is True
          and _integer(start) and _integer(end)
          and observed_at < start <= now < end and end - start <= 300_000,
          "return_lease_unproved")


def _gesture(value, viewport):
    _object(value, ("from", "to", "duration_ms", "end_hold_ms"))
    x, y, width, height = _rect(viewport)
    for point in (value["from"], value["to"]):
        _need(type(point) is list and len(point) == 2
              and all(type(v) in (int, float) and math.isfinite(v) for v in point)
              and x < point[0] < x + width and y < point[1] < y + height,
              "gesture_outside_viewport")
    # Illustrative geometry only. These are not qualified iOS activation values.
    _need(value["from"][0] == value["to"][0] == x + width / 2
          and y + .9 * height < value["from"][1] < y + height
          and value["to"][1] == y + height / 2, "gesture_shape_unproved")
    movement, hold = value["duration_ms"], value["end_hold_ms"]
    _need(_integer(movement) and _integer(hold) and movement > 0 and hold > 0
          and movement + hold <= 5000, "gesture_duration_unproved")


def _surface(value, proof):
    _object(value, ("template", "before", "after"))
    _need(value["template"] == VERSION, "template_unqualified")
    # True == 1 and 0.0 == 0 in Python. Both frames need their own type check.
    counts = ("switcher_containers", "home_grids", "card_count")
    for frame in (value["before"], value["after"]):
        _object(frame, ("kind", *counts))
        _need(all(_integer(frame[k]) for k in counts), "surface_unknown")
    _need(value["before"] == value["after"], "surface_pair_changed")
    frame = value["before"]
    kind = frame["kind"]
    if kind == "switcher":
        _need(proof["app"] == SPRINGBOARD and frame["switcher_containers"] == 1
              and frame["home_grids"] == 0, "switcher_unproved")
    elif kind == "home":
        _need(proof["app"] == SPRINGBOARD and frame["switcher_containers"] == 0
              and frame["home_grids"] == 1 and frame["card_count"] == 0, "home_unproved")
    elif kind == "app":
        _need(proof["app"] != SPRINGBOARD and frame["switcher_containers"] == 0
              and frame["home_grids"] == frame["card_count"] == 0, "app_surface_unproved")
    else:
        raise _Refused("surface_unknown")
    return kind


def _ack(value, action, correlation):
    _object(value, ("action", "correlation", "accepted", "delivery", "effect", "at_ms"))
    _need(value["action"] == action and value["correlation"] == correlation
          and _integer(value["at_ms"]), "ack_binding_unknown")
    _need(value["effect"] in ("pending", "changed", "unconfirmed"), "effect_unknown")
    _need(value["accepted"] is True and value["delivery"] == "acknowledged",
          "delivery_unproved")


def evaluate_fixture(trace):
    """Evaluate a synthetic trace; never return runtime authority or handles."""
    result = {"synthetic_only": True, "outcome": "unproved", "reason": "incomplete",
              "open_attempts": 0, "return_attempts": 0, "observations": 0,
              "opening_effect": None, "return_effect": None, "surface": None}
    try:
        _object(trace, ("version", "primitive", "initial", "now_ms", "gesture", "events"))
        _need(trace["version"] == VERSION and trace["primitive"] == "hypothetically_qualified_pr40",
              "primitive_unqualified")
        original = trace["initial"]
        _proof(original, trace["now_ms"])
        _need(original["app"] != SPRINGBOARD and original["authority"] == "full",
              "opening_authority_unproved")
        _gesture(trace["gesture"], original["viewport"])
        _need(type(trace["events"]) is list and len(trace["events"]) <= 6, "trace_unbounded")
        opened = returned = None
        current = observed_at = None
        destination_seen = False
        seen_revisions = {original["revision"]}
        for event in trace["events"]:
            _need(not destination_seen, "trace_already_finished")
            _need(type(event) is dict, "shape_unknown")
            kind = event.get("kind")
            if kind == "open_attempt":
                _object(event, ("kind", "proof", "now_ms", "gesture", "ack"))
                _need(result["open_attempts"] == 0, "opening_replay_forbidden")
                _proof(event["proof"], event["now_ms"])
                _need(event["now_ms"] >= trace["now_ms"], "opening_time_unknown")
                _same_context(event["proof"], original)
                _need(event["proof"]["authority"] == "full"
                      and event["proof"]["revision"] == original["revision"]
                      and event["proof"]["window"] == original["window"]
                      and event["gesture"] == trace["gesture"], "prepared_input_changed")
                # Equal numbers can have different JSON types at dispatch.
                _gesture(event["gesture"], event["proof"]["viewport"])
                result["open_attempts"] = 1  # Simulated consumption before ACK.
                _ack(event["ack"], "swipe_with_hold", "open-1")
                opened = event["ack"]["at_ms"]
                _need(opened >= event["now_ms"], "ack_time_unknown")
                result["opening_effect"] = event["ack"]["effect"]
            elif kind == "surface":
                _object(event, ("kind", "proof", "now_ms", "semantics"))
                _need(opened is not None and returned is None and result["observations"] < 2,
                      "observation_order_unproved")
                _proof(event["proof"], event["now_ms"],
                       after=opened if observed_at is None else observed_at)
                _need(event["proof"]["binding"] == original["binding"]
                      and event["proof"]["viewport"] == original["viewport"], "binding_changed")
                _need(event["proof"]["revision"] not in seen_revisions, "observation_revision_reused")
                result["surface"] = _surface(event["semantics"], event["proof"])
                if result["surface"] == "app":
                    _same_context(event["proof"], original)
                result["observations"] += 1
                current = event["proof"]
                observed_at = event["now_ms"]
                seen_revisions.add(current["revision"])
                result["outcome"] = "observed" if result["surface"] == "switcher" else "not_observed"
            elif kind == "return_attempt":
                _object(event, ("kind", "proof", "now_ms", "lease", "destination", "semantics", "ack"))
                _need(result["return_attempts"] == 0, "return_replay_forbidden")
                _need(current is not None and result["surface"] in ("switcher", "home"),
                      "return_source_unproved")
                _proof(event["proof"], event["now_ms"], after=observed_at)
                _same_context(event["proof"], current)
                _need(_surface(event["semantics"], event["proof"]) == result["surface"],
                      "return_source_unproved")
                _need(event["proof"]["authority"] == "navigation"
                      and event["proof"]["revision"] not in seen_revisions
                      and event["destination"] == original["app"], "return_authority_unproved")
                _return_lease(event["lease"], original["binding"], observed_at, event["now_ms"])
                result["return_attempts"] = 1
                seen_revisions.add(event["proof"]["revision"])
                _ack(event["ack"], "launch_app", "return-1")
                returned = event["ack"]["at_ms"]
                _need(returned >= event["now_ms"], "ack_time_unknown")
                result["return_effect"] = event["ack"]["effect"]
            elif kind == "destination":
                _object(event, ("kind", "proof", "now_ms", "semantics"))
                _need(returned is not None, "return_not_acknowledged")
                _proof(event["proof"], event["now_ms"], after=returned)
                _need(event["proof"]["revision"] not in seen_revisions, "observation_revision_reused")
                _need(event["proof"]["binding"] == original["binding"]
                      and event["proof"]["viewport"] == original["viewport"]
                      and event["proof"]["app"] == original["app"], "destination_unproved")
                _need(_surface(event["semantics"], event["proof"]) == "app", "destination_unproved")
                destination_seen = True
                result["outcome"] = "returned" if result["surface"] == "switcher" else "returned_without_switcher"
            else:
                raise _Refused("unsupported_event")  # Includes all card actions.
        result["reason"] = "synthetic_trace_only"
    except _Refused as error:
        result.update(outcome="unproved", reason=str(error))
    except (KeyError, TypeError, ValueError, OverflowError):
        result.update(outcome="unproved", reason="shape_unknown")
    return result
