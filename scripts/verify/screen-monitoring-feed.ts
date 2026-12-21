// Stand-in Client and viewer for Screen Monitoring (#53, #55, #56).
// Usage: bun screen-monitoring-feed.ts <out dir> <mac> <cookie header> <csrf> <jpeg> [hold seconds]
// The stand-in Client heartbeats every 250 ms, opens its capture socket on
// :3210 only while the heartbeat says "grid", sends <jpeg> twice a second
// while the socket says "grid", and closes it on "off". Unless hold > 0, a
// viewer on :8080 watches, leaves, watches again, and the run turns the switch
// off while it watches. With hold > 0 a viewer-less Client just follows the
// heartbeat for that long (the browser is the viewer). The viewer reports
// pc-01's tile on screen as soon as it opens and acknowledges each frame.
import { readFileSync, writeFileSync } from "node:fs";

const [outDir, mac, cookie, csrf, jpegPath, holdArg = "0"] = process.argv.slice(2);
const jpeg = readFileSync(jpegPath);
const hold = Number(holdArg);
const api = "127.0.0.1:3210";
const owner = "127.0.0.1:8080";
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const started = Date.now();
const events: string[] = [];
const note = (line: string) => {
  const stamped = `${((Date.now() - started) / 1000).toFixed(2)}s ${line}`;
  events.push(stamped);
  console.log(stamped);
};

// --- Stand-in Client: heartbeat-driven, like the real capture session.
let heartbeatWanted = "";
let capture: WebSocket | undefined;
let feeding: ReturnType<typeof setInterval> | undefined;
const socketTold: string[] = [];
let captureOpens = 0;
let captureCloses = 0;

function openCapture() {
  captureOpens += 1;
  const socket = new WebSocket(`ws://${api}/api/screen/capture`, {
    headers: { "X-OpenPiso-Mac": mac },
  } as unknown as string[]);
  capture = socket;
  socket.onmessage = (event) => {
    const tier = String(event.data);
    socketTold.push(tier);
    note(`capture socket told: ${tier}`);
    clearInterval(feeding);
    if (tier === "grid") feeding = setInterval(() => socket.send(jpeg), 500);
    else socket.close();
  };
  socket.onclose = () => {
    captureCloses += 1;
    note("capture socket closed");
    clearInterval(feeding);
    if (capture === socket) capture = undefined;
  };
}

let clientRunning = true;
const clientLoop = (async () => {
  while (clientRunning) {
    const response = await fetch(`http://${api}/api/identity/heartbeat`, {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-OpenPiso-Mac": mac },
      body: JSON.stringify({ hostname: "stand-in", client_version: "0.0.0", screen_monitoring_supported: true }),
    });
    const wanted = (await response.json()).screen_capture as string;
    if (wanted !== heartbeatWanted) note(`heartbeat says: ${wanted}`);
    heartbeatWanted = wanted;
    if (wanted === "grid" && !capture) openCapture();
    if (wanted === "off" && capture) capture.close();
    await sleep(250);
  }
})();

const until = async (label: string, condition: () => boolean, ms = 3000) => {
  const deadline = Date.now() + ms;
  while (!condition()) {
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${label}`);
    await sleep(50);
  }
};

if (hold > 0) {
  await sleep(hold * 1000);
  process.exit(0);
}

// --- Viewer.
const openViewer = (origin: string) =>
  new WebSocket(`ws://${owner}/web-admin/screens/feed`, {
    headers: { Cookie: cookie, Origin: origin },
  } as unknown as string[]);
const opened = (socket: WebSocket) =>
  new Promise<boolean>((resolve) => {
    socket.onopen = () => resolve(true);
    socket.onerror = () => resolve(false);
  });

await sleep(1000);
const idleWanted = heartbeatWanted;
const idleOpens = captureOpens;

// A page on the same host at another port must be refused.
const foreignOpened = await opened(openViewer("http://127.0.0.1:5173"));
note(`foreign-origin viewer opened: ${foreignOpened}`);

const received: { pcId: string; bytes: number; at: number }[] = [];
const watch = async () => {
  const viewer = openViewer(`http://${owner}`);
  viewer.binaryType = "arraybuffer";
  viewer.onmessage = (event) => {
    const bytes = new Uint8Array(event.data as ArrayBuffer);
    const pcId = new TextDecoder().decode(bytes.subarray(1, 1 + bytes[0]));
    received.push({ pcId, bytes: bytes.length - 1 - bytes[0], at: Date.now() });
    viewer.send(JSON.stringify({ ack: pcId }));
  };
  if (!(await opened(viewer))) throw new Error("viewer refused");
  viewer.send(JSON.stringify({ visible: ["pc-01"] }));
  note("viewer open, pc-01 on screen");
  return viewer;
};

const viewer = await watch();
await until("heartbeat grid", () => heartbeatWanted === "grid");
await sleep(3000);
viewer.close();
note("viewer closed by the page");
await until("heartbeat off", () => heartbeatWanted === "off");
await until("capture closed", () => capture === undefined);
const afterLeave = received.length;
await sleep(1000);
const framesAfterLeave = received.length - afterLeave;

// Watch again, then turn the switch off while watching.
const second = await watch();
let secondClosed = false;
second.onclose = () => {
  secondClosed = true;
  note("viewer closed by the Admin");
};
await until("capture reopened", () => capture !== undefined && socketTold.at(-1) === "grid");
const switched = await fetch(`http://${owner}/web-admin/screen-monitoring`, {
  method: "PUT",
  headers: {
    "Content-Type": "application/json",
    Cookie: cookie,
    Origin: `http://${owner}`,
    "X-CSRF-Token": csrf,
  },
  body: JSON.stringify({ enabled: false }),
});
note(`switch off: HTTP ${switched.status} ${await switched.text()}`);
await until("viewer closed", () => secondClosed);
await until("capture closed", () => capture === undefined);
await until("heartbeat off", () => heartbeatWanted === "off");
const refusedAfterOff = !(await opened(openViewer(`http://${owner}`)));

clientRunning = false;
await clientLoop;

const result = {
  idle_heartbeat: idleWanted,
  idle_capture_opens: idleOpens,
  foreign_origin_opened: foreignOpened,
  socket_told: socketTold,
  capture_opens: captureOpens,
  capture_closes: captureCloses,
  frames_received: received.length,
  frames_after_viewer_left: framesAfterLeave,
  frame_pc_ids: [...new Set(received.map((frame) => frame.pcId))],
  frame_bytes_match: received.every((frame) => frame.bytes === jpeg.length),
  first_watch_fps: afterLeave > 1 ? (afterLeave - 1) / ((received[afterLeave - 1].at - received[0].at) / 1000) : 0,
  switch_off_status: switched.status,
  viewer_closed_by_switch_off: secondClosed,
  viewer_refused_after_off: refusedAfterOff,
  final_heartbeat: heartbeatWanted,
  events,
};
writeFileSync(`${outDir}/screen-feed.json`, JSON.stringify(result, null, 2));
console.log(JSON.stringify({ ...result, events: undefined }));
process.exit(0);
