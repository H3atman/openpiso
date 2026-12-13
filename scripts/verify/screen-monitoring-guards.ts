// Stand-in Clients, impostors and a viewer for the capture socket guard
// rails (#59).
// Usage: bun screen-monitoring-guards.ts <out dir> <jpeg> <cookie header> <cap bytes> <marker> <mac 01> <mac 02> <mac 03> <mac 04> <mac 05>
// pc-01..pc-05 heartbeat every 500 ms (supported). A viewer on :8080 watches
// pc-01..pc-04 and acknowledges each frame. Then, in order:
// - pc-01, the real Client, feeds at 2 fps; an impostor posing as pc-01 is
//   refused, and pc-01's frames keep arriving.
// - a squatter takes pc-04's socket first and sends nothing; the real pc-04
//   is refused.
// - pc-02 sends 20 fps for 4 s; the viewer gets about the grid rate.
// - pc-01 sends one frame exactly <cap bytes> long (the JPEG padded); it is relayed.
// - pc-03 sends one ordinary frame, then <cap bytes> + 1; the Admin closes it
//   and pc-03 does not reconnect.
// - an impostor posing as pc-05, which nobody watches, is told off and sends
//   frames anyway; then the viewer puts pc-05 on screen; none arrive.
// Every frame carries <marker>. Writes <out dir>/guards.json, then keeps the
// heartbeats, pc-01's feed and the squatter going until <out dir>/guards.stop.
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { connect } from "node:net";

const [outDir, jpegPath, cookie, capArg, marker, ...macs] = process.argv.slice(2);
const cap = Number(capArg);
const jpeg = Buffer.concat([readFileSync(jpegPath), Buffer.from(marker)]);
const api = "127.0.0.1:3210";
const owner = "127.0.0.1:8080";
const pcs = macs.map((mac, i) => ({ pc_id: `pc-0${i + 1}`, mac }));
const macOf = (pc: string) => pcs.find((p) => p.pc_id === pc)!.mac;
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const decoder = new TextDecoder();

// --- Heartbeats keep pc-01..pc-05 online, supported, and report wanted state.
const wanted: Record<string, string> = {};
let running = true;
const heartbeats = (async () => {
  while (running) {
    await Promise.all(
      pcs.map(async ({ pc_id, mac }) => {
        const response = await fetch(`http://${api}/api/identity/heartbeat`, {
          method: "POST",
          headers: { "Content-Type": "application/json", "X-OpenPiso-Mac": mac },
          body: JSON.stringify({ hostname: `guard-${pc_id}`, client_version: "0.0.0", screen_monitoring_supported: true }),
        });
        wanted[pc_id] = (await response.json()).screen_capture;
      }),
    );
    await sleep(500);
  }
})();
async function untilWanted(pc: string, state: string) {
  for (let i = 0; i < 100 && wanted[pc] !== state; i++) await sleep(100);
  if (wanted[pc] !== state) throw new Error(`${pc} never became ${state}`);
}

// --- Viewer: per-PC frame log, acknowledging each.
const received: Record<string, { at: number; bytes: number; text: string }[]> = {};
const viewer = new WebSocket(`ws://${owner}/web-admin/screens/feed`, {
  headers: { Cookie: cookie, Origin: `http://${owner}` },
} as unknown as string[]);
viewer.binaryType = "arraybuffer";
viewer.onmessage = (event) => {
  const bytes = new Uint8Array(event.data as ArrayBuffer);
  const pc = decoder.decode(bytes.subarray(1, 1 + bytes[0]));
  const body = bytes.subarray(1 + bytes[0]);
  (received[pc] ??= []).push({ at: Date.now(), bytes: body.length, text: decoder.decode(body.subarray(-40)) });
  viewer.send(JSON.stringify({ ack: pc }));
};
await new Promise((resolve) => (viewer.onopen = resolve));
const show = (ids: string[]) => viewer.send(JSON.stringify({ visible: ids }));
show(["pc-01", "pc-02", "pc-03", "pc-04"]);

// A capture socket that records what it is told and how it closes.
type Capture = { socket: WebSocket; told: string[]; closed?: number };
async function openCapture(pc: string): Promise<Capture> {
  const socket = new WebSocket(`ws://${api}/api/screen/capture`, {
    headers: { "X-OpenPiso-Mac": macOf(pc) },
  } as unknown as string[]);
  const capture: Capture = { socket, told: [] };
  socket.onmessage = (event) => capture.told.push(String(event.data));
  socket.onclose = (event) => (capture.closed = event.code);
  await new Promise((resolve, reject) => {
    socket.onopen = resolve;
    socket.onerror = reject;
  });
  for (let i = 0; i < 50 && capture.told.length === 0; i++) await sleep(20);
  return capture;
}
const frameOf = (label: string) => Buffer.concat([jpeg, Buffer.from(` ${label}`)]);
// The HTTP status of a capture upgrade, via raw TCP (the WebSocket API hides it).
function upgradeStatus(pc: string): Promise<number> {
  return new Promise((resolve, reject) => {
    const socket = connect(3210, "127.0.0.1", () =>
      socket.write(
        "GET /api/screen/capture HTTP/1.1\r\nHost: 127.0.0.1:3210\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n" +
          "Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n" +
          `X-OpenPiso-Mac: ${macOf(pc)}\r\n\r\n`,
      ),
    );
    socket.once("data", (data) => {
      socket.destroy();
      resolve(Number(/^HTTP\/1\.1 (\d+)/.exec(data.toString())?.[1] ?? 0));
    });
    socket.once("error", reject);
  });
}
const count = (pc: string, since = 0) => (received[pc] ?? []).filter((f) => f.at >= since).length;

// pc-01: the real Client feeds at 2 fps; an impostor posing as it is refused.
await untilWanted("pc-01", "grid");
const pc01 = await openCapture("pc-01");
let pc01Frames = 0;
const pc01Feed = setInterval(() => pc01.socket.send(frameOf(`pc-01 ${pc01Frames++}`)), 500);
await sleep(1200);
const impostor01Status = await upgradeStatus("pc-01");
const afterImpostor = Date.now();
await sleep(1500);
const pc01FramesAfterImpostor = count("pc-01", afterImpostor);

// pc-04: a squatter connects first and stays silent; the real Client is refused.
await untilWanted("pc-04", "grid");
const squatter04 = await openCapture("pc-04");
const real04Status = await upgradeStatus("pc-04");

// pc-02 at 20 fps for 4 s.
await untilWanted("pc-02", "grid");
const pc02 = await openCapture("pc-02");
const fastStart = Date.now();
for (let n = 0; Date.now() - fastStart < 4000; n++) {
  pc02.socket.send(frameOf(`pc-02 fast ${n}`));
  await sleep(50);
}
await sleep(300);
const fastSent = Math.round((Date.now() - fastStart) / 50);
const fastReceived = count("pc-02", fastStart);
pc02.socket.close();

// pc-01: a frame exactly at the cap (the JPEG padded; decoders ignore the tail).
clearInterval(pc01Feed);
await sleep(600);
const atCap = Buffer.alloc(cap, 0x20);
frameOf("pc-01 at-cap").copy(atCap);
const atCapSince = Date.now();
pc01.socket.send(atCap);
await sleep(800);
const atCapRelayed = (received["pc-01"] ?? []).filter((f) => f.at >= atCapSince).map((f) => f.bytes);
const pc01Keep = setInterval(() => pc01.socket.send(frameOf(`pc-01 ${pc01Frames++}`)), 500);

// pc-03: one ordinary frame, then one byte over the cap.
await untilWanted("pc-03", "grid");
const pc03 = await openCapture("pc-03");
pc03.socket.send(frameOf("pc-03 ordinary"));
await sleep(800);
const overSince = Date.now();
pc03.socket.send(Buffer.alloc(cap + 1, 0x20));
for (let i = 0; i < 50 && pc03.closed === undefined; i++) await sleep(50);
const pc03FramesAfterOver = count("pc-03", overSince);

// pc-05, nobody watching: an impostor is told off and sends frames anyway.
const impostor05 = await openCapture("pc-05");
for (let n = 0; n < 10; n++) {
  try {
    impostor05.socket.send(frameOf(`pc-05 UNASKED ${n}`));
  } catch {}
}
await sleep(300);
show(["pc-01", "pc-02", "pc-03", "pc-04", "pc-05"]);
await sleep(1500);
const unaskedReceived = (received["pc-05"] ?? []).filter((f) => f.text.includes("UNASKED")).length;
show(["pc-01", "pc-02", "pc-03", "pc-04"]);

const summary = {
  impostor_01_status: impostor01Status,
  pc_01_frames_after_impostor: pc01FramesAfterImpostor,
  real_04_status: real04Status,
  squatter_04_told: squatter04.told,
  fast_02_sent: fastSent,
  fast_02_received: fastReceived,
  fast_02_received_fps: fastReceived / 4,
  at_cap_bytes_sent: cap,
  at_cap_relayed_bytes: atCapRelayed,
  over_cap_03_close_code: pc03.closed ?? null,
  pc_03_frames_after_over_cap: pc03FramesAfterOver,
  impostor_05_told: impostor05.told,
  impostor_05_closed: impostor05.closed !== undefined,
  unasked_05_received: unaskedReceived,
};
writeFileSync(`${outDir}/guards.json`, JSON.stringify(summary, null, 2));
console.log(JSON.stringify(summary));

// Hold for the browser: pc-01 feeding, pc-04 squatted, pc-03 closed for good.
while (!existsSync(`${outDir}/guards.stop`)) await sleep(200);
clearInterval(pc01Keep);
running = false;
await heartbeats;
process.exit(0);
