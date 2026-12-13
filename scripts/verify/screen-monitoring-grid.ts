// A shop of stand-in Clients for the Screens grid (#56) and enlarged view (#57).
// Usage: bun screen-monitoring-grid.ts <out dir> <jpeg> <fleet json> [frame ms] [enlarged jpeg]
// <fleet json> is `[{ "pc_id", "mac", "role" }]`. Every PC but an `offline`
// one heartbeats every 500 ms; `old` omits screen_monitoring_supported, as a
// Client from before Screen Monitoring. A `feed` PC opens its capture socket
// while its heartbeat says "grid" or "enlarged" and sends <jpeg> every
// [frame ms] (500) while the socket says "grid", or [enlarged jpeg] (default
// <jpeg>) while it says "enlarged", on the same socket; each with its send time in epoch ms as 13
// ASCII digits after the JPEG's end (decoders ignore trailing bytes, the slow
// page reads it). A `silent` PC does the same but sends no frames until
// <out dir>/<pc_id>.resume exists. After each round the current wanted state
// of every PC goes to <out dir>/wanted.json. Runs until <out dir>/fleet.stop
// exists, then writes <out dir>/grid-fleet.json, including every tier each
// capture socket was told.
import { existsSync, readFileSync, renameSync, writeFileSync } from "node:fs";

type Role = "feed" | "silent" | "old" | "offline";
type Pc = { pc_id: string; mac: string; role: Role };

const [outDir, jpegPath, fleetPath, frameMs = "500", enlargedPath = jpegPath] = process.argv.slice(2);
const jpegs: Record<string, Buffer> = { grid: readFileSync(jpegPath), enlarged: readFileSync(enlargedPath) };
const fleet = JSON.parse(readFileSync(fleetPath, "utf8")) as Pc[];
const api = "127.0.0.1:3210";
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

type Stand = {
  wanted: string;
  capture?: WebSocket;
  transitions: string[];
  captureOpens: number;
  socketTold: string[];
  framesSent: number;
};
const stands = new Map<string, Stand>(
  fleet.map((pc) => [pc.pc_id, { wanted: "off", transitions: [], captureOpens: 0, socketTold: [], framesSent: 0 }]),
);

function openCapture(pc: Pc, stand: Stand) {
  stand.captureOpens += 1;
  const socket = new WebSocket(`ws://${api}/api/screen/capture`, {
    headers: { "X-OpenPiso-Mac": pc.mac },
  } as unknown as string[]);
  stand.capture = socket;
  let feeding: ReturnType<typeof setInterval> | undefined;
  socket.onmessage = (event) => {
    clearInterval(feeding);
    const tier = String(event.data);
    stand.socketTold.push(tier);
    const jpeg = jpegs[tier];
    if (!jpeg) return socket.close();
    feeding = setInterval(() => {
      if (pc.role === "silent" && !existsSync(`${outDir}/${pc.pc_id}.resume`)) return;
      socket.send(Buffer.concat([jpeg, Buffer.from(String(Date.now()))]));
      stand.framesSent += 1;
    }, Number(frameMs));
  };
  socket.onclose = () => {
    clearInterval(feeding);
    if (stand.capture === socket) stand.capture = undefined;
  };
}

async function heartbeat(pc: Pc, stand: Stand) {
  const body: Record<string, unknown> = { hostname: `stand-in-${pc.pc_id}`, client_version: "0.0.0" };
  if (pc.role !== "old") body.screen_monitoring_supported = true;
  const response = await fetch(`http://${api}/api/identity/heartbeat`, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-OpenPiso-Mac": pc.mac },
    body: JSON.stringify(body),
  });
  const wanted = (await response.json()).screen_capture as string;
  if (wanted !== stand.wanted) stand.transitions.push(wanted);
  stand.wanted = wanted;
  if (pc.role === "old") return;
  if (wanted !== "off" && !stand.capture) openCapture(pc, stand);
  if (wanted === "off" && stand.capture) stand.capture.close();
}

const online = fleet.filter((pc) => pc.role !== "offline");
while (!existsSync(`${outDir}/fleet.stop`)) {
  await Promise.all(online.map((pc) => heartbeat(pc, stands.get(pc.pc_id)!)));
  const wanted = Object.fromEntries([...stands].map(([id, stand]) => [id, stand.wanted]));
  writeFileSync(`${outDir}/wanted.json.tmp`, JSON.stringify(wanted));
  renameSync(`${outDir}/wanted.json.tmp`, `${outDir}/wanted.json`);
  await sleep(500);
}

const summary = Object.fromEntries(
  fleet.map((pc) => {
    const stand = stands.get(pc.pc_id)!;
    return [
      pc.pc_id,
      {
        role: pc.role,
        transitions: stand.transitions,
        capture_opens: stand.captureOpens,
        socket_told: stand.socketTold,
        frames_sent: stand.framesSent,
      },
    ];
  }),
);
writeFileSync(`${outDir}/grid-fleet.json`, JSON.stringify(summary, null, 2));
process.exit(0);
