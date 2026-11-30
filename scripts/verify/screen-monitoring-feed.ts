// Stand-in Client and viewer for the Screen Monitoring thin slice (#53).
// Usage: bun screen-monitoring-feed.ts <out dir> <mac> <cookie header> <jpeg> [hold seconds]
// The Client connects to :3210 and pushes <jpeg> twice a second while told
// "grid". Unless hold > 0, a viewer then connects to :8080 and the run asserts
// the relay; with hold > 0 the Client just feeds for that long (for the browser).
import { readFileSync, writeFileSync } from "node:fs";

const [outDir, mac, cookie, jpegPath, holdArg = "0"] = process.argv.slice(2);
const jpeg = readFileSync(jpegPath);
const hold = Number(holdArg);
const log: string[] = [];
const note = (line: string) => {
  log.push(line);
  console.log(line);
};
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

const wanted: string[] = [];
const client = new WebSocket("ws://127.0.0.1:3210/api/screen/capture", {
  headers: { "X-OpenPiso-Mac": mac },
} as unknown as string[]);
let feeding: ReturnType<typeof setInterval> | undefined;
client.onmessage = (event) => {
  const state = String(event.data);
  wanted.push(state);
  note(`client told: ${state}`);
  clearInterval(feeding);
  if (state === "grid") feeding = setInterval(() => client.send(jpeg), 500);
};
await new Promise((resolve, reject) => {
  client.onopen = resolve;
  client.onerror = reject;
});
await sleep(300);

if (hold > 0) {
  await sleep(hold * 1000);
  process.exit(0);
}

const openViewer = (origin: string) =>
  new WebSocket("ws://127.0.0.1:8080/web-admin/screens/feed", {
    headers: { Cookie: cookie, Origin: origin },
  } as unknown as string[]);

// A page on the same host at another port must be refused.
const foreign = openViewer("http://127.0.0.1:5173");
const foreignOpened = await new Promise<boolean>((resolve) => {
  foreign.onopen = () => resolve(true);
  foreign.onerror = () => resolve(false);
});
note(`foreign-origin viewer opened: ${foreignOpened}`);

const viewer = openViewer("http://127.0.0.1:8080");
viewer.binaryType = "arraybuffer";
const received: { pcId: string; bytes: number; at: number }[] = [];
viewer.onmessage = (event) => {
  const bytes = new Uint8Array(event.data as ArrayBuffer);
  const pcId = new TextDecoder().decode(bytes.subarray(1, 1 + bytes[0]));
  received.push({ pcId, bytes: bytes.length - 1 - bytes[0], at: Date.now() });
};
await new Promise((resolve, reject) => {
  viewer.onopen = resolve;
  viewer.onerror = reject;
});
await sleep(3000);
viewer.close();
await sleep(500);

const span = received.length > 1 ? (received.at(-1)!.at - received[0].at) / 1000 : 0;
const result = {
  wanted,
  foreign_origin_opened: foreignOpened,
  frames_received: received.length,
  frame_pc_ids: [...new Set(received.map((frame) => frame.pcId))],
  frame_bytes_match: received.every((frame) => frame.bytes === jpeg.length),
  fps: span > 0 ? (received.length - 1) / span : 0,
};
note(JSON.stringify(result));
writeFileSync(`${outDir}/screen-feed.json`, JSON.stringify(result, null, 2));
client.close();
process.exit(0);
