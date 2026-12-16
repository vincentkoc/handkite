"""Read-only Notes outcome contract. Never changes receipts or authorizes input.

The v1 producer extensions are intentionally not synthesized from a normal
Observe response. Until a backend emits them, the result is unknown. The Notes
search template currently has synthetic coverage only.
"""
import json
import re
import time


class _Unproved(Exception):
    pass


def _need(condition, reason):
    if not condition:
        raise _Unproved(reason)


def _object(value, keys):
    _need(type(value) is dict and set(value) == set(keys), "invalid_proof_shape")
    return value


def _string(value, limit=256):
    _need(type(value) is str and 0 < len(value.encode("utf-8")) <= limit
          and not any(ord(c) < 32 or ord(c) == 127 for c in value), "invalid_proof_shape")
    return value


def _integer(value):
    _need(type(value) is int and 0 <= value <= 2**53 - 1, "invalid_proof_shape")
    return value


def _target(value):
    _need(type(value) is str and re.fullmatch(r"t_[0-9a-f]{32}", value), "invalid_proof_shape")
    return value


def _unique_object(pairs):
    value = {}
    for key, item in pairs:
        _need(key not in value, "duplicate_proof_key")
        value[key] = item
    return value


def _same_json(left, right):
    # Python equality alone equates True, 1 and 1.0, even inside containers.
    if type(left) is not type(right):
        return False
    if type(left) is dict:
        return left.keys() == right.keys() and all(_same_json(left[k], right[k]) for k in left)
    if type(left) is list:
        return len(left) == len(right) and all(_same_json(a, b) for a, b in zip(left, right))
    return left == right


def _payload(reply, *, allow_error=False):
    _need(type(reply) is dict, "missing_producer_response")
    result = reply.get("result", reply)
    _need(type(result) is dict, "missing_producer_response")
    _need("isError" not in result or type(result["isError"]) is bool, "invalid_proof_shape")
    _need(allow_error or result.get("isError", False) is False, "producer_refused")
    value = result.get("structuredContent")
    if "content" in result:
        # The first text block mirrors the primary payload. Action replies
        # can append an independent observation and an image.
        blocks = result["content"]
        _need(type(blocks) is list and blocks and type(blocks[0]) is dict
              and blocks[0].get("type") == "text", "missing_producer_response")
        encoded = blocks[0].get("text")
        _need(type(encoded) is str and len(encoded) <= 2 * 1024 * 1024, "missing_producer_response")
        decoded = json.loads(encoded, object_pairs_hook=_unique_object)
        _need("structuredContent" not in result or _same_json(value, decoded),
              "producer_payload_conflict")
        value = decoded
    _need(type(value) is dict, "missing_producer_response")
    return value


def _extension(payload, key, fields):
    _need(key in payload, key + "_missing")
    value = _object(payload[key], {"version", "producer", *fields})
    _need(type(value["version"]) is int and value["version"] == 1
          and value["producer"] == "handkite.notes", "unsupported_proof_version")
    return value


def _binding(value):
    value = _object(value, ("device", "session", "owner", "folder", "app"))
    for field in value.values():
        _string(field)
    _need(value["app"] == "com.apple.mobilenotes", "wrong_app")
    return value


def _ownership(payload):
    owned = _extension(payload, "notes_owned_note", ("binding", "ownership_id", "note_id",
                       "marker", "creation", "text", "created_at_ms", "readback_at_ms"))
    _binding(owned["binding"])
    for key in ("ownership_id", "note_id", "marker"):
        _string(owned[key])
    create = _object(owned["creation"], ("token", "target_id", "accepted", "effect", "origin"))
    text = _object(owned["text"], ("token", "accepted", "effect", "value", "value_truncated"))
    _target(create["target_id"])
    _need(_integer(create["token"]) > 0 and _integer(text["token"]) > create["token"]
          and create["accepted"] is True and create["effect"] == "changed"
          and create["origin"] == "new_empty_editor" and text["accepted"] is True
          and text["effect"] == "changed" and text["value"] == owned["marker"]
          and text["value_truncated"] is False, "owned_creation_unproved")
    _need(_integer(owned["created_at_ms"]) <= _integer(owned["readback_at_ms"]),
          "owned_creation_unproved")
    return owned


def _ack(payload, owned):
    ack = _extension(payload, "notes_delete_ack", ("binding", "ownership_id", "note_id",
                     "token", "target_id", "acknowledged_at_ms", "association"))
    _need(_binding(ack["binding"]) == owned["binding"]
          and ack["ownership_id"] == owned["ownership_id"] and ack["note_id"] == owned["note_id"],
          "delete_ownership_mismatch")
    _need(_integer(ack["token"]) > owned["text"]["token"]
          and _integer(ack["acknowledged_at_ms"]) >= owned["readback_at_ms"]
          and ack["association"] == "unique_owned_note_context", "delete_ownership_mismatch")
    _target(ack["target_id"])
    _need(ack["target_id"] != owned["creation"]["target_id"], "delete_target_reused")
    receipt = payload.get("receipt")
    _need(type(receipt) is dict and receipt.get("accepted") is True
          and receipt.get("action_kind") == "tap_element"
          # Accepted ACKs omit delivery; this producer only emits delivery for
          # refusals. No present value supplies affirmative acknowledgement.
          and "delivery" not in payload
          and payload.get("effect") in ("pending", "changed", "unconfirmed"), "delete_not_acknowledged")
    delta = payload.get("target_delta")
    _need(type(delta) is dict and delta.get("consumed") == [ack["target_id"]], "delete_token_mismatch")
    updates = payload.get("effect_updates")
    _need(type(updates) is list and len(updates) <= 128, "delete_token_mismatch")
    matches = [u for u in updates if type(u) is dict and u.get("token") == ack["token"]]
    _need(len(matches) == 1 and type(matches[0].get("token")) is int
          and matches[0].get("target_id") == ack["target_id"]
          and matches[0].get("effect") in ("pending", "changed", "unconfirmed"), "delete_token_mismatch")
    return ack


def _frame(value, owned):
    value = _object(value, ("source", "query", "query_truncated", "query_mode", "folder",
                           "search_generation", "native_scope_id", "native_query_id",
                           "global_context", "note_cells", "empty_result"))
    _need(value["source"] == "fresh_complete", "search_not_fresh_complete")
    _need(value["query"] == owned["marker"] and value["query_truncated"] is False
          and value["query_mode"] == "exact_marker" and value["folder"] == owned["binding"]["folder"],
          "search_scope_mismatch")
    for key in ("search_generation", "native_scope_id", "native_query_id"):
        _string(value[key])
    _need(value["global_context"] == "public", "search_context_unproved")
    _need(type(value["note_cells"]) is list and not value["note_cells"], "search_results_not_empty")
    empty = _object(value["empty_result"], ("source", "kind", "label", "displayed"))
    _need(empty["source"] == "native" and empty["kind"] == "XCUIElementTypeStaticText"
          and empty["label"] == "No Results" and empty["displayed"] is True,
          "positive_empty_results_unproved")
    return value


def _search(payload, owned, ack, now):
    proof = _extension(payload, "notes_search_proof", ("binding", "ownership_id", "delete_token",
                       "delete_target_id", "template", "capture_kind", "window", "guards",
                       "before", "after"))
    _need(_binding(proof["binding"]) == owned["binding"]
          and proof["ownership_id"] == owned["ownership_id"], "search_binding_mismatch")
    _need(type(proof["delete_token"]) is int and proof["delete_token"] == ack["token"]
          and proof["delete_target_id"] == ack["target_id"], "delete_token_mismatch")
    _need(proof["template"] == "notes_exact_marker_search_en_v1"
          and proof["capture_kind"] == "paired_full", "search_template_unproved")
    window = _object(proof["window"], ("started_unix_ms", "finished_unix_ms"))
    start, finish = (_integer(window[k]) for k in ("started_unix_ms", "finished_unix_ms"))
    _need(ack["acknowledged_at_ms"] < start <= finish <= now and finish - start <= 5000
          and now - finish < 5000, "search_window_unproved")
    guards = _object(proof["guards"], ("native_unlocked", "app", "owner", "session",
                                      "global_context", "display", "expiry"))
    _need(all(v is True for v in guards.values()), "search_guards_unproved")
    meta = payload.get("metadata")
    _need(type(meta) is dict and meta.get("device") == owned["binding"]["device"]
          and _same_json(meta.get("window"), window) and type(meta.get("revision")) is int
          and meta["revision"] >= 0, "observation_binding_mismatch")
    state = meta.get("state")
    _need(type(state) is dict and state.get("lock") == "unlocked" and state.get("wda_ready") is True
          and state.get("foreground_app") == owned["binding"]["app"], "search_guards_unproved")
    before, after = (_frame(proof[side], owned) for side in ("before", "after"))
    _need(before == after, "search_pair_changed")


def qualify_delete(creation, deletion, observation, *, now_ms=None):
    """Reduce producer evidence to an outcome, never input authority or a new effect.

    Arguments are MCP responses, not caller assertions of ownership/completeness.
    Missing producer extensions fail closed. No values or identifiers escape in
    the result; the original responses remain unmodified in the caller's memory.
    """
    result = {"version": 1, "semantic_outcome": "unknown", "reason": "missing_producer_response",
              "delete_effect": None, "delete_accepted": None}
    try:
        # An acknowledged, terminal Unconfirmed reply is an MCP error. Retain
        # its original effect; only the independent semantic outcome can pass.
        delete = _payload(deletion, allow_error=True)
        effect, receipt = delete.get("effect"), delete.get("receipt", {})
        result["delete_effect"] = effect if effect in ("pending", "changed", "unconfirmed") else None
        if type(receipt) is dict and (receipt.get("accepted") is None or type(receipt.get("accepted")) is bool):
            result["delete_accepted"] = receipt.get("accepted")
        owned = _ownership(_payload(creation))
        ack = _ack(delete, owned)
        _search(_payload(observation), owned, ack, _integer(int(time.time() * 1000) if now_ms is None else now_ms))
        result.update(semantic_outcome="absent", reason="paired_exact_search_empty")
    except _Unproved as error:
        result["reason"] = str(error)
    except (ValueError, TypeError, KeyError, UnicodeError, RecursionError):
        result["reason"] = "invalid_proof_shape"
    return result
