// A second Screens viewer for the enlarged view (#57), next to the real page.
// Usage: bun screen-monitoring-viewer.ts <out dir> <cookie header> <pc id>...
// Opens the viewer socket on :8080, reports the given PCs' tiles on screen
// (never enlarged), and acknowledges every frame at once. Records each frame's
// PC, JPEG byte size (without the stand-in's 13-digit send time), and receipt
// time. Runs until <out dir>/viewer.stop exists, then writes
// <out dir>/viewer.json.
import { existsSync, writeFileSync } from "node:fs";

const [outDir, cookie, ...visible] = process.argv.slice(2);
const owner = "127.0.0.1:8080";
const frames: { pc_id: string; bytes: number; at: number }[] = [];
const socket = new WebSocket(`ws://${owner}/web-admin/screens/feed`, {
  headers: { Cookie: cookie, Origin: `http://${owner}` },
} as unknown as string[]);
socket.binaryType = "arraybuffer";
let closed = false;
socket.onopen = () => socket.send(JSON.stringify({ visible }));
socket.onclose = () => (closed = true);
socket.onmessage = (event) => {
  const bytes = new Uint8Array(event.data as ArrayBuffer);
  const pcId = new TextDecoder().decode(bytes.subarray(1, 1 + bytes[0]));
  frames.push({ pc_id: pcId, bytes: bytes.length - 1 - bytes[0] - 13, at: Date.now() });
  socket.send(JSON.stringify({ ack: pcId }));
};
while (!existsSync(`${outDir}/viewer.stop`) && !closed) await Bun.sleep(100);
socket.close();
writeFileSync(`${outDir}/viewer.json`, JSON.stringify({ closed_early: closed, frames }, null, 2));
process.exit(0);
