"""Synthetic producer contract only; these are not captured Notes templates."""
import copy
import json
import unittest

from notes_delete_proof import qualify_delete


TARGET = "t_" + "a" * 32
BINDING = {"device": "fixture_phone", "session": "session-1", "owner": "owner-1",
           "folder": "folder-1", "app": "com.apple.mobilenotes"}


def envelope(value):
    return {"result": {"structuredContent": value}}


def fixtures():
    owned = {"version": 1, "producer": "handkite.notes", "binding": BINDING.copy(),
             "ownership_id": "owned-1", "note_id": "note-1", "marker": "PublicFixtureNote",
             "creation": {"token": 1, "target_id": "t_" + "b" * 32, "accepted": True,
                          "effect": "changed", "origin": "new_empty_editor"},
             "text": {"token": 2, "accepted": True, "effect": "changed",
                      "value": "PublicFixtureNote", "value_truncated": False},
             "created_at_ms": 100, "readback_at_ms": 200}
    ack = {"version": 1, "producer": "handkite.notes", "binding": BINDING.copy(),
           "ownership_id": "owned-1", "note_id": "note-1", "token": 3,
           "target_id": TARGET, "acknowledged_at_ms": 300,
           "association": "unique_owned_note_context"}
    delete = {"receipt": {"accepted": True, "action_kind": "tap_element"},
              "effect": "unconfirmed", "target_delta": {"consumed": [TARGET]},
              "effect_updates": [{"token": 3, "target_id": TARGET, "effect": "unconfirmed"}],
              "notes_delete_ack": ack}
    frame = {"source": "fresh_complete", "query": "PublicFixtureNote",
             "query_truncated": False, "query_mode": "exact_marker",
             "folder": "folder-1", "search_generation": "search-1",
             "native_scope_id": "scope-1", "native_query_id": "query-1",
             "global_context": "public", "note_cells": [],
             "empty_result": {"source": "native", "kind": "XCUIElementTypeStaticText",
                              "label": "No Results", "displayed": True}}
    proof = {"version": 1, "producer": "handkite.notes", "binding": BINDING.copy(),
             "ownership_id": "owned-1", "delete_token": 3, "delete_target_id": TARGET,
             "template": "notes_exact_marker_search_en_v1", "capture_kind": "paired_full",
             "window": {"started_unix_ms": 400, "finished_unix_ms": 500},
             "guards": {k: True for k in ("native_unlocked", "app", "owner", "session",
                                         "global_context", "display", "expiry")},
             "before": copy.deepcopy(frame), "after": copy.deepcopy(frame)}
    current = {"metadata": {"device": "fixture_phone", "revision": 9,
                             "window": proof["window"].copy(),
                             "state": {"lock": "unlocked", "wda_ready": True,
                                       "foreground_app": "com.apple.mobilenotes"}},
               "notes_search_proof": proof}
    return envelope({"notes_owned_note": owned}), envelope(delete), envelope(current)


class NotesDeleteProofTests(unittest.TestCase):
    def qualify(self, values=None, now=600):
        return qualify_delete(*(values or fixtures()), now_ms=now)

    def test_positive_semantic_absence_preserves_terminal_unconfirmed_and_inputs(self):
        values = fixtures()
        values[1]["result"]["isError"] = True
        original = copy.deepcopy(values)
        result = self.qualify(values)
        self.assertEqual(result, {"version": 1, "semantic_outcome": "absent",
                                 "reason": "paired_exact_search_empty",
                                 "delete_effect": "unconfirmed", "delete_accepted": True})
        self.assertEqual(values, original)
        self.assertNotIn("PublicFixtureNote", repr(result))

    def test_actual_current_response_without_new_provenance_is_unknown(self):
        values = fixtures()
        for index, key in [(0, "notes_owned_note"), (1, "notes_delete_ack"), (2, "notes_search_proof")]:
            v = copy.deepcopy(values)
            v[index]["result"]["structuredContent"].pop(key)
            self.assertEqual(self.qualify(v)["semantic_outcome"], "unknown")

    def test_delete_cannot_consume_the_creation_handle_again(self):
        values = fixtures()
        owned = values[0]["result"]["structuredContent"]["notes_owned_note"]
        owned["creation"]["target_id"] = TARGET
        result = self.qualify(values)
        self.assertEqual(result["semantic_outcome"], "unknown")
        self.assertEqual(result["reason"], "delete_target_reused")
        self.assertIs(result["delete_accepted"], True)
        self.assertEqual(result["delete_effect"], "unconfirmed")

    def test_both_native_frames_are_required(self):
        for side in ("before", "after"):
            for path, value in [("source", "cached"), ("source", "delta"),
                                ("source", "viewport"), ("global_context", "secure"),
                                ("query", "AnotherFixture"), ("query_truncated", True),
                                ("query_mode", "contains"), ("folder", "another-folder"),
                                ("note_cells", ["note-1"]), ("note_cells", ["other-note"]),
                                ("note_cells", ["note-1", "note-1"])]:
                v = fixtures();v[2]["result"]["structuredContent"]["notes_search_proof"][side][path] = value
                with self.subTest(side=side, path=path, value=value):
                    self.assertEqual(self.qualify(v)["semantic_outcome"], "unknown")
            for field, value in [("displayed", False), ("displayed", None), ("source", "ocr"),
                                 ("kind", "XCUIElementTypeCell"), ("label", "No Match")]:
                v = fixtures();v[2]["result"]["structuredContent"]["notes_search_proof"][side]["empty_result"][field] = value
                self.assertEqual(self.qualify(v)["semantic_outcome"], "unknown")

    def test_control_disappearance_and_full_xml_absence_are_not_deletion(self):
        v = fixtures();p = v[2]["result"]["structuredContent"]
        p.pop("notes_search_proof");p["accessibility_tree"] = "<Application><Table/></Application>"
        p["targets"] = [];p["capture_kind"] = "paired"
        self.assertEqual(self.qualify(v)["semantic_outcome"], "unknown")

    def test_identity_replacement_and_exact_token_mismatch_refuse(self):
        for field in BINDING:
            v = fixtures();v[2]["result"]["structuredContent"]["notes_search_proof"]["binding"][field] = "replacement"
            self.assertEqual(self.qualify(v)["semantic_outcome"], "unknown")
        for field, value in [("delete_token", 4), ("delete_target_id", "t_" + "c"*32),
                             ("ownership_id", "replacement")]:
            v = fixtures();v[2]["result"]["structuredContent"]["notes_search_proof"][field] = value
            self.assertEqual(self.qualify(v)["semantic_outcome"], "unknown")
        for field in ("native_scope_id", "native_query_id", "search_generation"):
            v = fixtures();v[2]["result"]["structuredContent"]["notes_search_proof"]["after"][field] = "replacement"
            self.assertEqual(self.qualify(v)["semantic_outcome"], "unknown")

    def test_stale_future_pre_ack_and_guard_refusals(self):
        for now in (499, 5501):
            self.assertEqual(self.qualify(now=now)["semantic_outcome"], "unknown")
        v = fixtures();p = v[2]["result"]["structuredContent"]
        p["notes_search_proof"]["window"]["started_unix_ms"] = 250
        p["metadata"]["window"]["started_unix_ms"] = 250
        self.assertEqual(self.qualify(v)["semantic_outcome"], "unknown")
        for guard in fixtures()[2]["result"]["structuredContent"]["notes_search_proof"]["guards"]:
            v = fixtures();v[2]["result"]["structuredContent"]["notes_search_proof"]["guards"][guard] = False
            self.assertEqual(self.qualify(v)["semantic_outcome"], "unknown")

    def test_unknown_delivery_duplicate_or_replaced_delete_never_qualifies(self):
        for accepted in (None, False, 1):
            v = fixtures();v[1]["result"]["structuredContent"]["receipt"]["accepted"] = accepted
            self.assertEqual(self.qualify(v)["semantic_outcome"], "unknown")
        v = fixtures();p = v[1]["result"]["structuredContent"]
        p["effect_updates"] *= 2
        self.assertEqual(self.qualify(v)["semantic_outcome"], "unknown")
        v = fixtures();v[1]["result"]["structuredContent"]["delivery"] = "unknown"
        self.assertEqual(self.qualify(v)["semantic_outcome"], "unknown")

    def test_present_error_flag_requires_boolean_in_every_envelope(self):
        for index in range(3):
            for value in (None, 0, 1, [], {}, "", "false"):
                v = fixtures();v[index]["result"]["isError"] = value
                with self.subTest(index=index, value=value):
                    self.assertEqual(self.qualify(v)["semantic_outcome"], "unknown")
        v = fixtures()
        for response in v:
            response["result"]["isError"] = False
        self.assertEqual(self.qualify(v)["semantic_outcome"], "absent")

    def test_present_delivery_never_invents_an_acknowledgement(self):
        # This producer omits delivery on ACKs; its only delivery values are
        # refusal classifications, not affirmative delivery proof.
        for value in ("unknown", "not_sent", "UNKNOWN", "uncertain", "sent",
                      "acknowledged", "", None, False, 0, [], {}):
            v = fixtures();v[1]["result"]["structuredContent"]["delivery"] = value
            with self.subTest(value=value):
                self.assertEqual(self.qualify(v)["semantic_outcome"], "unknown")
        self.assertEqual(self.qualify()["semantic_outcome"], "absent")

    def test_versions_extra_assertions_malformed_and_truncated_data_refuse(self):
        for key in ("notes_owned_note", "notes_delete_ack", "notes_search_proof"):
            index = ["notes_owned_note", "notes_delete_ack", "notes_search_proof"].index(key)
            for patch in ({"version": 2}, {"complete": True}):
                v = fixtures();v[index]["result"]["structuredContent"][key].update(patch)
                self.assertEqual(self.qualify(v)["semantic_outcome"], "unknown")
        for value in (None, [], "private text", {"result": {"structuredContent": None}}):
            self.assertEqual(qualify_delete(value, value, value, now_ms=600)["semantic_outcome"], "unknown")

    def test_error_or_conflicting_observation_and_text_only_payload(self):
        v = fixtures();v[2]["result"]["isError"] = True
        self.assertEqual(self.qualify(v)["semantic_outcome"], "unknown")
        v = fixtures();v[2]["result"]["content"] = [{"type": "text", "text": "{}"}]
        self.assertEqual(self.qualify(v)["semantic_outcome"], "unknown")
        v = fixtures()
        for item in v:
            payload = item["result"].pop("structuredContent")
            item["result"]["content"] = [{"type": "text", "text": json.dumps(payload)}]
        self.assertEqual(self.qualify(v)["semantic_outcome"], "absent")

    def test_present_content_cannot_hide_a_broken_primary_mirror(self):
        for index in range(3):
            values = fixtures()
            result = values[index]["result"]
            text = {"type": "text", "text": json.dumps(result["structuredContent"])}
            for content in (None, {}, "private", [], [None], [None, text],
                            [{"text": text["text"]}], [dict(text, type="image")],
                            [{"type": "text", "text": False}]):
                with self.subTest(index=index, content_type=type(content).__name__):
                    result["content"] = content
                    outcome = self.qualify(values)
                    self.assertEqual(outcome["semantic_outcome"], "unknown")
                    self.assertNotIn("private", json.dumps(outcome))

    def test_only_the_primary_block_mirrors_the_proof(self):
        for include_image in [False, True]:
            values = fixtures()
            for i, response in enumerate(values):
                result = response["result"]
                blocks = [{"type": "text", "text": json.dumps(result["structuredContent"])}]
                if i == 1:
                    blocks.append({"type": "text", "text": '{"metadata":{"revision":3}}'})
                if include_image:
                    blocks.append({"type": "image", "mimeType": "image/png", "data": "AQID"})
                result["content"] = blocks
            self.assertEqual(self.qualify(values)["semantic_outcome"], "absent")

    def test_mirrored_proof_requires_matching_json_types(self):
        for index, path, replacement in [
            (0, ("notes_owned_note", "version"), True),
            (1, ("receipt", "accepted"), 1),
            (1, ("effect_updates", 0, "token"), 3.0),
            (2, ("notes_search_proof", "guards", "owner"), 1),
        ]:
            with self.subTest(path=path):
                values = fixtures()
                result = values[index]["result"]
                payload = result["structuredContent"]
                result["content"] = [{"type": "text", "text": json.dumps(payload, sort_keys=True)}]
                self.assertEqual(self.qualify(values)["semantic_outcome"], "absent")
                for key in path[:-1]:
                    payload = payload[key]
                payload[path[-1]] = replacement
                outcome = self.qualify(values)
                self.assertEqual(outcome["semantic_outcome"], "unknown")
                self.assertEqual(outcome["reason"], "producer_payload_conflict")

    def test_explicit_null_structured_content_conflicts_with_text_proof(self):
        values = fixtures()
        result = values[2]["result"]
        result["content"] = [{"type": "text", "text": json.dumps(result["structuredContent"])}]
        result["structuredContent"] = None
        self.assertEqual(self.qualify(values)["reason"], "producer_payload_conflict")

    def test_observation_window_requires_integer_copy_of_search_window(self):
        values = fixtures()
        metadata = values[2]["result"]["structuredContent"]["metadata"]
        metadata["window"]["started_unix_ms"] = 400.0
        outcome = self.qualify(values)
        self.assertEqual(outcome["semantic_outcome"], "unknown")
        self.assertEqual(outcome["reason"], "observation_binding_mismatch")

    def test_duplicate_text_payload_keys_cannot_hide_an_incompatible_version(self):
        v = fixtures();p = v[0]["result"].pop("structuredContent")
        text = json.dumps(p).replace('"version": 1', '"version": 2, "version": 1')
        v[0]["result"]["content"] = [{"type": "text", "text": text}]
        self.assertEqual(self.qualify(v)["semantic_outcome"], "unknown")


if __name__ == "__main__":
    unittest.main()
