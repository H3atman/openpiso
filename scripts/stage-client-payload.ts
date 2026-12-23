// Stages the Client payload the Admin installer carries for Client Update
// (ADR-0095): copies the Client installer to <out-dir>/client-setup.exe, signs
// it with the Admin's updater key (TAURI_SIGNING_PRIVATE_KEY and
// TAURI_SIGNING_PRIVATE_KEY_PASSWORD, read by `tauri signer sign` from the
// environment), and verifies the signature against the public key in the
// Admin's tauri.conf.json, the key the Client Guard compiles in.
//
// Refuses OPENPISO_UPDATE_PUBKEY, and a Guard executable that does not carry
// that public key: the override is for test builds only, and a release whose
// Guard carries another key rejects every update.
//
// `reuse` stages the previous release's Client installer and its signature
// instead, when the Client's build inputs did not change (ADR-0095's skip
// rule). It never signs: it copies both only when the signature already
// verifies against the Admin's public key, and stages nothing otherwise.
// There is no Guard executable to check; a changed key counts as a change.
//
//   bun run scripts/stage-client-payload.ts <client-installer> <guard-exe> <out-dir>
//   bun run scripts/stage-client-payload.ts reuse <client-installer> <signature> <out-dir>
import { mkdir } from "node:fs/promises";
import { createPublicKey, verify } from "node:crypto";
import { join, resolve } from "node:path";

const rootDir = `${import.meta.dir}/..`;

// minisign key and signature files are base64 text; the second line of each is
// the base64 payload: 2-byte algorithm, 8-byte key id, then the key or signature.
function minisignLine(base64File: string, what: string): Buffer {
  const line = Buffer.from(base64File.trim(), "base64")
    .toString("utf8")
    .split("\n")[1];
  if (!line) throw new Error(`Malformed minisign ${what}`);
  return Buffer.from(line, "base64");
}

/** True when `signature` (a Tauri `.sig` file) signs `data` with `pubkey`
 *  (Tauri's base64 updater pubkey). Accepts only prehashed ("ED") signatures,
 *  which is what `tauri signer sign` writes. */
function signatureVerifies(
  data: Uint8Array,
  signature: string,
  pubkey: string,
): boolean {
  const key = minisignLine(pubkey, "public key");
  const sig = minisignLine(signature, "signature");
  if (key.length !== 42 || key.subarray(0, 2).toString() !== "Ed")
    throw new Error("Unsupported minisign public key");
  if (sig.length !== 74 || sig.subarray(0, 2).toString() !== "ED") return false;
  if (!sig.subarray(2, 10).equals(key.subarray(2, 10))) return false;
  const publicKey = createPublicKey({
    key: {
      kty: "OKP",
      crv: "Ed25519",
      x: key.subarray(10).toString("base64url"),
    },
    format: "jwk",
  });
  const digest = new Bun.CryptoHasher("blake2b512").update(data).digest();
  return verify(null, digest, publicKey, sig.subarray(10));
}

async function releasePubkey(): Promise<string> {
  const config: { plugins?: { updater?: { pubkey?: unknown } } } =
    await Bun.file(
      join(rootDir, "apps/admin/src-tauri/tauri.conf.json"),
    ).json();
  const pubkey = config.plugins?.updater?.pubkey;
  if (typeof pubkey !== "string" || !pubkey.trim())
    throw new Error("No Admin updater public key in tauri.conf.json");
  return pubkey;
}

/** Stages a Client installer and its existing signature, after checking the
 *  signature verifies against `pubkey`. */
export async function stageReused(
  clientInstaller: string,
  signature: string,
  outDir: string,
  pubkey: string,
): Promise<void> {
  const installer = await Bun.file(clientInstaller).bytes();
  const sig = await Bun.file(signature).text();
  if (!installer.length || !signatureVerifies(installer, sig, pubkey))
    throw new Error(
      `The previous Client installer's signature does not verify against the Admin's updater public key: ${clientInstaller}`,
    );
  await mkdir(outDir, { recursive: true });
  await Bun.write(join(outDir, "client-setup.exe"), installer);
  await Bun.write(join(outDir, "client-setup.exe.sig"), sig);
  console.info(
    `Staged ${clientInstaller} and its verified signature unchanged`,
  );
}

async function stage(
  clientInstaller: string,
  guardExe: string,
  outDir: string,
): Promise<void> {
  if (process.env.OPENPISO_UPDATE_PUBKEY !== undefined)
    throw new Error(
      "OPENPISO_UPDATE_PUBKEY is set: it is a test-only override, and a release Guard must carry the Admin's updater key",
    );
  const pubkey = await releasePubkey();
  // build.rs embeds the key as a string literal (env!), so its bytes appear as is.
  if (!Buffer.from(await Bun.file(guardExe).bytes()).includes(pubkey))
    throw new Error(
      `The Client Guard does not carry the Admin's updater public key: ${guardExe}`,
    );
  const installer = Bun.file(clientInstaller);
  if (!(await installer.exists()) || !installer.size)
    throw new Error(`Client installer is missing: ${clientInstaller}`);

  await mkdir(outDir, { recursive: true });
  // Absolute: the signer runs from apps/client.
  const payload = resolve(outDir, "client-setup.exe");
  await Bun.write(payload, installer);
  const signer = Bun.spawn(
    ["bun", "--cwd", "apps/client", "tauri", "signer", "sign", payload],
    { cwd: rootDir, stdout: "ignore", stderr: "inherit" },
  );
  if ((await signer.exited) !== 0)
    throw new Error("tauri signer sign failed for the Client installer");

  const ok = signatureVerifies(
    await Bun.file(payload).bytes(),
    await Bun.file(`${payload}.sig`).text(),
    pubkey,
  );
  if (!ok)
    throw new Error(
      "The Client installer signature does not verify against the Admin's updater public key",
    );
  console.info(`Staged and verified ${payload} and ${payload}.sig`);
}

if (import.meta.main) {
  const args = Bun.argv.slice(2);
  if (args[0] === "reuse" && args.length === 4) {
    const [, clientInstaller, signature, outDir] = args;
    await stageReused(
      clientInstaller,
      signature,
      outDir,
      await releasePubkey(),
    );
  } else if (args.length === 3) {
    const [clientInstaller, guardExe, outDir] = args;
    await stage(clientInstaller, guardExe, outDir);
  } else {
    throw new Error(
      "Usage: stage-client-payload.ts <client-installer> <guard-exe> <out-dir> | reuse <client-installer> <signature> <out-dir>",
    );
  }
}
