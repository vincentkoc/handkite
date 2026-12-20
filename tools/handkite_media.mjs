// Adapter for the streaming media interface. The caller owns session creation.
// No credentials, service URLs, device transports or raw input events here.
import { createInterface } from "node:readline";

const ntpOffsetMs = 2_208_988_800_000;
const refuse = () => {
  throw new Error("Media proposal unavailable");
};

function point(axis, extent) {
  const n = typeof axis === "object" && axis !== null && Object.keys(axis).length === 1
    ? axis.absolute
    : axis;
  if (!Number.isInteger(n) || n < 0 || n >= extent) refuse();
  return n;
}

function dimensions(size) {
  if (
    !Array.isArray(size) || size.length !== 2 ||
    !size.every((n) => Number.isInteger(n) && n > 0 && n <= 16384)
  ) refuse();
  return size;
}

export class MediaBridge {
  constructor(viewport, send) {
    this.viewport = viewport === undefined ? undefined : dimensions(viewport);
    this.send = send;
    this.pictures = new WeakMap();
  }

  receive(event) {
    if (event.type === "view") {
      if (!this.viewport && (event.backend !== "native" || event.can_tap !== false)) refuse();
      this.view = event;
      // The encoder can keep sending the previous image while a newer packet
      // arrives. Its old revision can never authorize an action in this view.
      this.cursor = undefined;
    } else if (event.type === "frame") {
      // A packet can already be in the host pipe when the proposal leaves.
      if (!this.view && event.revision !== null) return;
      if (event.revision !== null && event.revision !== this.view.revision) refuse();
      const picture = new Uint8Array(Buffer.from(event.jpeg, "base64"));
      this.frame = { picture, id: event.frame_id, revision: event.revision };
      this.pictures.set(picture, this.frame);
    } else refuse();
  }

  source() {
    if (!this.frame) refuse();
    return Promise.resolve(this.frame.picture);
  }

  handle(event, media) {
    if (event.type === "accepted") return;
    if (event.type === "safety") {
      if (event.checking === true) {
        this.held = true;
        this.cursor = undefined;
      } else if (event.checking === false && event.outcome === "allowed") {
        this.held = false;
      } else refuse();
      return;
    }
    if (event.type !== "cmd") refuse();
    const cmd = event.command;
    if (["computer.finish", "computer.stop", "computer.hangup"].includes(cmd.type)) {
      return "stop";
    }
    if (this.held) refuse();
    if (["computer.wait", "computer.inspect"].includes(cmd.type)) return;
    if (!this.viewport || this.view?.backend === "native") refuse();
    if (!["computer.move", "computer.click", "computer.tap"].includes(cmd.type)) refuse();

    // Use the actual object returned to the encoder. Never choose a nearby timestamp.
    if (!Number.isSafeInteger(event.ntp)) refuse();
    const sent = media.frames.filter((f) => Math.round(f.at * 1000) + ntpOffsetMs === event.ntp);
    if (sent.length !== 1) refuse();
    const frame = this.pictures.get(sent[0].picture);
    if (!frame || !this.view || frame.revision !== this.view.revision || frame.id !== this.frame?.id) {
      this.cursor = undefined;
      return; // Already in flight or superseded. Do not queue the command.
    }
    const [width, height] = dimensions(media.size);
    const [ow, oh] = dimensions(media.original);
    const [vw, vh] = this.viewport;
    // Allow encoder rounding, never crop, inset, rotate or infer logical points.
    if (
      Math.abs(ow * vh - oh * vw) > vw + vh ||
      Math.abs(width * oh - height * ow) > ow + oh
    ) refuse();

    if ("x" in cmd || "y" in cmd) {
      this.cursor = {
        id: frame.id,
        x: point(cmd.x, width) * vw / width,
        y: point(cmd.y, height) * vh / height,
      };
    }
    if (this.cursor?.id !== frame.id) refuse();
    if (cmd.type === "computer.move") return;
    if (
      !this.view.can_tap || ("button" in cmd && cmd.button !== "left") ||
      ("count" in cmd && cmd.count !== 1) || "modifiers" in cmd || "keys" in cmd
    ) refuse();

    const { x, y } = this.cursor;
    const hits = this.view.targets.filter(({ rect: [left, top, w, h] }) =>
      x >= left && x < left + w && y >= top && y < top + h
    );
    if (hits.length !== 1 || hits[0].text_only) refuse();
    const request = {
      type: "tap",
      target_id: hits[0].target_id,
      frame_id: frame.id,
      view_id: this.view.view_id,
      revision: frame.revision,
    };
    this.cursor = this.view = undefined;
    this.send(request);
  }
}

// Call from a local provider, passing a factory for an authorized Media instance.
// This function owns the media lifetime and reserves stdout for Handkite.
export async function runMedia({ viewport, createMedia }) {
  const input = createInterface({ input: process.stdin, crlfDelay: Infinity });
  const send = (value) => process.stdout.write(JSON.stringify(value) + "\n");
  const bridge = new MediaBridge(viewport, send);
  let media, hello, pump, wake;
  const waitForInput = () =>
    new Promise((resolve) => {
      wake = resolve;
    });
  const startGoal = (event) => {
    if (hello || event.type !== "hello" || event.version !== 1 || !event.video || !event.goal) refuse();
    hello = event;
  };
  try {
    const lines = input[Symbol.asyncIterator]();
    const first = await lines.next();
    if (first.done) refuse();
    startGoal(JSON.parse(first.value));
    while (!bridge.frame) {
      const row = await lines.next();
      if (row.done) refuse();
      bridge.receive(JSON.parse(row.value));
    }
    media = await createMedia({ source: () => bridge.source() });
    let disconnected = false;
    const disconnect = () => {
      disconnected = true;
      wake?.();
    };
    pump = (async () => {
      for await (const line of lines) {
        const update = JSON.parse(line);
        if (update.type === "hello") startGoal(update);
        else bridge.receive(update);
        wake?.();
        wake = undefined;
      }
    })().then(disconnect, disconnect);
    await media.open();
    if (disconnected || media.over) refuse();
    media.text(hello.goal);
    while (!disconnected && !media.over) {
      const event = await media.next(100);
      if (disconnected) refuse();
      if (event && bridge.handle(event, media) === "stop") {
        // Keep reading preview packets until the host has settled the tap.
        // A failed readback instead closes the session without a stop receipt.
        while (!bridge.view && !disconnected) await waitForInput();
        if (disconnected) refuse();
        if (hello.more && event.command.type === "computer.finish") {
          if (bridge.held || media.over) refuse();
          send({ type: "next", view_id: bridge.view.view_id });
          hello = bridge.view = bridge.cursor = undefined;
          // A prior frame may still be in the encoder. Wait for this task's view and pixels.
          while (
            !disconnected && (!hello || !bridge.view || bridge.frame?.revision !== bridge.view.revision)
          ) {
            await waitForInput();
          }
          if (disconnected || media.over) refuse();
          media.text(hello.goal);
          continue;
        }
        send({ type: "stop" });
        return;
      }
    }
    refuse();
  } finally {
    input.close();
    if (media) await media.close();
    await pump;
  }
}
