import { afterEach, expect, test } from "bun:test";
import { mkdtemp, mkdir, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { clientBuildChanged } from "./client-build-changed";

const bump = (path: string, before: string, after: string) => ({
  path,
  before,
  after,
});

test("a change outside the paths known not to feed the Client build counts", () => {
  for (const path of [
    "apps/client/src/App.svelte",
    "apps/client-guard/src/main.rs",
    "crates/openpiso-core/src/guard.rs",
    "packages/ui/src/theme.css",
    "apps/admin/src-tauri/tauri.conf.json",
    "LICENSE",
    ".github/workflows/release.yml",
    "scripts/stage-client-payload.ts",
    "something-new.txt",
  ])
    expect(
      clientBuildChanged(
        [{ path, before: "a", after: "b" }],
        "0.12.16",
        "0.12.17",
      ),
    ).toBe(true);
});

test("changes only to paths that do not feed the Client build do not count", () => {
  const changes = [
    "apps/admin/src-tauri/src/server.rs",
    "apps/admin/src/App.svelte",
    "apps/web-admin/src/lib/pages/DashboardPage.svelte",
    "docs/adr/0095-client-update-from-the-server-pc.md",
    "docs/releases/v0.12.17.md",
    "scripts/verify/client-update.sh",
    "scripts/windows/installer-smoke.ps1",
    "firmware/esp32-coinslot/openpiso-coinslot.ino",
    "README.md",
    "scripts/prepare-release.ts",
    "scripts/bump-version.test.ts",
    "scripts/client-build-changed.ts",
    "scripts/guard-stand-in.ts",
    "clippy.toml",
    ".gitignore",
  ].map((path) => ({ path, before: "a", after: "b" }));
  expect(clientBuildChanged(changes, "0.12.16", "0.12.17")).toBe(false);
  expect(clientBuildChanged([], "0.12.16", "0.12.17")).toBe(false);
});

test("the version bump alone does not count", () => {
  const changes = [
    bump(
      "Cargo.toml",
      '[workspace.package]\nversion = "0.12.16"\n[workspace.dependencies]\nserde = { version = "1" }\n',
      '[workspace.package]\nversion = "0.12.17"\n[workspace.dependencies]\nserde = { version = "1" }\n',
    ),
    bump(
      "Cargo.lock",
      '[[package]]\nname = "client-guard"\nversion = "0.12.16"\n\n[[package]]\nname = "serde"\nversion = "1.0.0"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\n',
      '[[package]]\nname = "client-guard"\nversion = "0.12.17"\n\n[[package]]\nname = "serde"\nversion = "1.0.0"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\n',
    ),
    bump(
      "bun.lock",
      '{\n  "workspaces": {\n    "apps/client": {\n      "name": "@openpiso/client",\n      "version": "0.12.16",\n    },\n  },\n}\n',
      '{\n  "workspaces": {\n    "apps/client": {\n      "name": "@openpiso/client",\n      "version": "0.12.17",\n    },\n  },\n}\n',
    ),
    bump(
      "apps/client/package.json",
      '{ "name": "@openpiso/client", "version": "0.12.16" }',
      '{ "name": "@openpiso/client", "version": "0.12.17" }',
    ),
    bump(
      "apps/client/src-tauri/tauri.conf.json",
      '{ "version": "0.12.16", "identifier": "org.openpiso.client" }',
      '{ "version": "0.12.17", "identifier": "org.openpiso.client" }',
    ),
    bump(
      "apps/admin/src-tauri/tauri.conf.json",
      '{ "version": "0.12.16", "plugins": { "updater": { "pubkey": "KEY" } } }',
      '{ "version": "0.12.17", "plugins": { "updater": { "pubkey": "KEY" } } }',
    ),
    bump(
      "package.json",
      '{ "version": "0.12.16" }',
      '{ "version": "0.12.17" }',
    ),
    bump(
      "packages/ui/package.json",
      '{ "version": "0.12.16" }',
      '{ "version": "0.12.17" }',
    ),
  ];
  expect(clientBuildChanged(changes, "0.12.16", "0.12.17")).toBe(false);
});

test("a version file that changed beyond the bump counts", () => {
  const cases = [
    // The release public key the Guard compiles in.
    bump(
      "apps/admin/src-tauri/tauri.conf.json",
      '{ "version": "0.12.16", "plugins": { "updater": { "pubkey": "OLD" } } }',
      '{ "version": "0.12.17", "plugins": { "updater": { "pubkey": "NEW" } } }',
    ),
    // A third-party crate that happens to move between the release versions.
    bump(
      "Cargo.lock",
      '[[package]]\nname = "other"\nversion = "0.12.16"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\n',
      '[[package]]\nname = "other"\nversion = "0.12.17"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\n',
    ),
    bump(
      "apps/client/package.json",
      '{ "version": "0.12.16", "dependencies": { "svelte": "^5.39.6" } }',
      '{ "version": "0.12.17", "dependencies": { "svelte": "^5.40.0" } }',
    ),
    // Bumped to a version other than the one being released.
    bump(
      "package.json",
      '{ "version": "0.12.16" }',
      '{ "version": "0.12.18" }',
    ),
    // Added or removed.
    { path: "Cargo.toml", before: null, after: 'version = "0.12.17"' },
    { path: "bun.lock", before: "{}", after: null },
  ];
  for (const change of cases)
    expect(clientBuildChanged([change], "0.12.16", "0.12.17")).toBe(true);
});

let repo: string | undefined;
afterEach(async () => {
  if (repo) await rm(repo, { recursive: true, force: true });
  repo = undefined;
});

// A git hook (the pre-push hook runs these tests) exports GIT_DIR and its
// siblings, which would point every git command here at the real repository
// instead of the temporary one.
const outsideAnyRepository = Object.fromEntries(
  Object.entries(process.env).filter(([name]) => !name.startsWith("GIT_")),
);

async function git(...args: string[]): Promise<string> {
  const proc = Bun.spawn(["git", ...args], {
    cwd: repo,
    stdout: "pipe",
    stderr: "pipe",
    env: {
      ...outsideAnyRepository,
      GIT_AUTHOR_NAME: "t",
      GIT_AUTHOR_EMAIL: "t@example.invalid",
      GIT_COMMITTER_NAME: "t",
      GIT_COMMITTER_EMAIL: "t@example.invalid",
    },
  });
  const out = await new Response(proc.stdout).text();
  if ((await proc.exited) !== 0)
    throw new Error(
      `git ${args.join(" ")}: ${await new Response(proc.stderr).text()}`,
    );
  return out.trim();
}

async function write(files: Record<string, string>): Promise<void> {
  for (const [path, text] of Object.entries(files)) {
    await mkdir(dirname(join(repo!, path)), { recursive: true });
    await Bun.write(join(repo!, path), text);
  }
}

async function cli(...args: string[]) {
  const proc = Bun.spawn(
    ["bun", join(import.meta.dir, "client-build-changed.ts"), ...args],
    { cwd: repo, stdout: "pipe", stderr: "pipe", env: outsideAnyRepository },
  );
  return {
    out: (await new Response(proc.stdout).text()).trim(),
    code: await proc.exited,
  };
}

const versioned = (version: string) => ({
  "Cargo.toml": `[workspace.package]\nversion = "${version}"\n`,
  "apps/client/package.json": `{ "name": "@openpiso/client", "version": "${version}" }\n`,
});

test("the CLI answers from the git history between the previous tag and the commit", async () => {
  repo = await mkdtemp(join(tmpdir(), "client-build-changed-"));
  await git("init", "-q", "-b", "main");
  await write({ ...versioned("0.12.16"), "apps/client/src/main.ts": "one\n" });
  await git("add", "-A");
  await git("commit", "-q", "-m", "release 0.12.16");
  await git("tag", "v0.12.16");

  await write({
    "apps/admin/src-tauri/src/server.rs": "admin only\n",
    "docs/a.md": "doc\n",
  });
  await git("add", "-A");
  await git("commit", "-q", "-m", "admin work");
  await write(versioned("0.12.17"));
  await git("add", "-A");
  await git("commit", "-q", "-m", "bump");
  await git("tag", "v0.12.17");
  expect(await cli("v0.12.16", "v0.12.17")).toEqual({
    out: "unchanged",
    code: 0,
  });

  await write({ "apps/client/src/main.ts": "two\n" });
  await git("add", "-A");
  await git("commit", "-q", "-m", "client work");
  await write(versioned("0.12.18"));
  await git("add", "-A");
  await git("commit", "-q", "-m", "bump");
  await git("tag", "v0.12.18");
  expect(await cli("v0.12.17", "v0.12.18")).toEqual({
    out: "changed",
    code: 0,
  });

  // A file moved out of a Client path counts on its old side.
  await git("mv", "apps/client/src/main.ts", "docs/main.ts");
  await git("commit", "-q", "-m", "move");
  await write(versioned("0.12.19"));
  await git("add", "-A");
  await git("commit", "-q", "-m", "bump");
  await git("tag", "v0.12.19");
  expect(await cli("v0.12.18", "v0.12.19")).toEqual({
    out: "changed",
    code: 0,
  });

  // An unknown tag is an error, never "unchanged".
  const missing = await cli("v0.0.0", "v0.12.19");
  expect(missing.out).not.toBe("unchanged");
  expect(missing.code).not.toBe(0);
});
