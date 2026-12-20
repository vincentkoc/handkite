import test from "node:test";
import assert from "node:assert/strict";
import { MediaBridge } from "./handkite_media.mjs";

const target = { target_id: "first", rect: [10, 20, 20, 20], text_only: false };
const click = { type: "computer.click", x: { absolute: 40 }, y: 60 };
const packet = { type: "frame", revision: 7, frame_id: 3, jpeg: "YWJj" };
const event = (command = click) => ({ type: "cmd", command, ntp: 2_208_988_810_123 });

async function setup(targets = [target]) {
  const actions = [];
  const bridge = new MediaBridge([100, 200], (request) => actions.push(request));
  bridge.receive({ type: "view", revision: 7, view_id: "v7", can_tap: true, targets });
  bridge.receive(packet);
  const picture = await bridge.source();
  const media = { size: [200, 400], original: [300, 600], frames: [{ at: 10.123, picture }] };
  return { media, bridge, actions };
}

test("native preview accepts changing JPEG sizes without a control viewport", async () => {
  const bridge = new MediaBridge(undefined, () => assert.fail("unexpected input"));
  const view = { type: "view", backend: "native", revision: 7, can_tap: false, targets: [] };
  bridge.receive(view);
  bridge.receive(packet);
  assert.equal((await bridge.source()).length, 3);
  bridge.receive({ ...packet, frame_id: 4, jpeg: "YWJjZA==" });
  assert.equal((await bridge.source()).length, 4);
  assert.throws(() => bridge.handle(event(), {}));
  assert.throws(() => bridge.receive({ ...view, can_tap: true }));
  assert.throws(() => bridge.receive({ ...view, backend: "wda" }));
  assert.equal(bridge.handle(event({ type: "computer.finish" }), {}), "stop");
});

test("a named frame and a unique hit produce one opaque native proposal", async () => {
  const { media, bridge, actions } = await setup();
  bridge.handle(event(), media);
  bridge.handle(event(), media);
  assert.deepEqual(actions, [{ type: "tap", target_id: "first", view_id: "v7", revision: 7, frame_id: 3 }]);
});

test("the cursor is scoped to one frame", async () => {
  const { media, bridge, actions } = await setup();
  bridge.handle(event({ ...click, type: "computer.move" }), media);
  assert.equal(actions.length, 0);
  bridge.handle(event({ type: "computer.click" }), media);
  assert.equal(actions.length, 1);
});

test("superseded and foreign frames are never actionable", async () => {
  const { media, bridge, actions } = await setup();
  bridge.receive({ ...packet, frame_id: 4 });
  bridge.handle(event(), media);
  media.frames[0].picture = new Uint8Array(3);
  bridge.handle(event(), media);
  assert.deepEqual(actions, []);
});

test("bad geometry, ambiguous hits, held actions and partial gestures stop", async () => {
  for (const targets of [[], [target, target], [{ ...target, text_only: true }]]) {
    const { media, bridge, actions } = await setup(targets);
    assert.throws(() => bridge.handle(event(), media));
    assert.deepEqual(actions, []);
  }
  for (
    const cmd of [
      event({ ...click, count: 2 }),
      event({ ...click, x: -1 }),
      event({ ...click, button: "right" }),
      event({ ...click, x: { relative: 2 } }),
      event({ type: "computer.drag" }),
      { ...event(), ntp: 1 },
      { type: "lost" },
      { type: "safety", checking: false, outcome: "blocked" },
    ]
  ) {
    const { media, bridge, actions } = await setup();
    assert.throws(() => bridge.handle(cmd, media));
    assert.deepEqual(actions, []);
  }
  const { media, bridge, actions } = await setup();
  assert.throws(() => bridge.handle(event(), { ...media, original: [600, 300] }));
  bridge.handle({ type: "safety", checking: true }, media);
  assert.throws(() => bridge.handle(event(), media));
  assert.deepEqual(actions, []);
});

test("an already buffered frame during input cannot re-arm a tap", async () => {
  const { media, bridge, actions } = await setup();
  bridge.handle(event(), media);
  bridge.receive(packet);
  bridge.receive({ ...packet, frame_id: 4, revision: null });
  bridge.handle(event(), media);
  bridge.receive({ type: "view", revision: 8, view_id: "v8", can_tap: true, targets: [target] });
  bridge.handle(event(), media);
  assert.equal(actions.length, 1);
});
