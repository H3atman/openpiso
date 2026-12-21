import { afterAll, beforeAll, expect, test } from "bun:test";
import { mkdtemp, readdir, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { stageReused } from "./stage-client-payload";

const rootDir = join(import.meta.dir, "..");
let dir: string;

// A throwaway key per run, made and used by the same `tauri signer` the
// release uses.
async function signer(...args: string[]): Promise<void> {
  const proc = Bun.spawn(
    ["bun", "--cwd", "apps/client", "tauri", "signer", ...args],
    {
      cwd: rootDir,
      stdout: "ignore",
      stderr: "pipe",
      env: {
        ...process.env,
        TAURI_SIGNING_PRIVATE_KEY: undefined,
        TAURI_SIGNING_PRIVATE_KEY_PASSWORD: undefined,
      },
    },
  );
  if ((await proc.exited) !== 0)
    throw new Error(
      `tauri signer ${args[0]}: ${await new Response(proc.stderr).text()}`,
    );
}

async function key(name: string): Promise<string> {
  await signer("generate", "--ci", "-w", join(dir, name), "-p", "throwaway");
  return (await Bun.file(join(dir, `${name}.pub`)).text()).trim();
}

async function signed(name: string, keyName: string, bytes: string) {
  const installer = join(dir, name);
  await Bun.write(installer, bytes);
  await signer("sign", "-f", join(dir, keyName), "-p", "throwaway", installer);
  return { installer, signature: `${installer}.sig` };
}

let releaseKey: string;
beforeAll(async () => {
  dir = await mkdtemp(join(tmpdir(), "stage-client-payload-"));
  releaseKey = await key("release.key");
  await key("other.key");
});
afterAll(() => rm(dir, { recursive: true, force: true }));

test("a previous release's Client that verifies is staged byte for byte, never re-signed", async () => {
  const { installer, signature } = await signed(
    "OpenPiso.Client_0.12.14_x64-setup.exe",
    "release.key",
    "client 0.12.14",
  );
  const out = join(dir, "out-ok");
  await stageReused(installer, signature, out, releaseKey);
  expect(await Bun.file(join(out, "client-setup.exe")).text()).toBe(
    "client 0.12.14",
  );
  expect(await Bun.file(join(out, "client-setup.exe.sig")).text()).toBe(
    await Bun.file(signature).text(),
  );
});

test("a previous release's Client that does not verify is refused and nothing is staged", async () => {
  const other = await signed("other-key.exe", "other.key", "client");
  const tampered = await signed("tampered.exe", "release.key", "client");
  await Bun.write(tampered.installer, "client, changed");
  for (const [name, { installer, signature }] of [
    ["other-key", other],
    ["tampered", tampered],
  ] as const) {
    const out = join(dir, `out-${name}`);
    await expect(
      stageReused(installer, signature, out, releaseKey),
    ).rejects.toThrow("does not verify");
    expect(await readdir(out).catch(() => [])).toEqual([]);
  }
});
