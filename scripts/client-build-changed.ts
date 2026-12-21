// Decides whether a release must build the Client, or may carry the previous
// release's Client installer unchanged (ADR-0095's skip rule): prints
// "changed" or "unchanged" for the commits between the previous release's tag
// and the release tag being built. Run from the repository root.
//
// Conservative: every changed path counts unless it is on NOT_CLIENT_INPUTS,
// and the version files count unless they differ only by the two release
// versions. Any error exits non-zero, which the release workflow treats as
// "changed".
//
//   bun run scripts/client-build-changed.ts <previous-tag> <tag>

export type FileChange = {
  path: string;
  /** Contents at the previous release; null when the file did not exist. */
  before: string | null;
  /** Contents at the commit being released; null when it was removed. */
  after: string | null;
};

// Paths no Client or Guard build reads. The Client crate's dev-dependency on
// the Admin is not built for a release, and an Admin dependency change still
// shows in Cargo.lock or bun.lock, which count. The Admin's tauri.conf.json
// counts: the Guard's build.rs compiles in the release public key from it.
const NOT_CLIENT_INPUT_DIRS = [
  "apps/admin/",
  "apps/web-admin/",
  "docs/",
  "firmware/",
  "scripts/verify/",
  "scripts/windows/",
  ".github/ISSUE_TEMPLATE/",
];
const NOT_CLIENT_INPUT_FILES = [
  "README.md",
  "CONTRIBUTING.md",
  "SECURITY.md",
  "AGENTS.md",
  "CLAUDE.md",
  "CODING_STANDARDS.md",
  ".gitignore",
  "clippy.toml",
  ".github/workflows/pr-check.yml",
  ".github/workflows/guide.yml",
  // Release and lint helpers, run beside the builds, never by them.
  "scripts/bump-version.ts",
  "scripts/bump-version.test.ts",
  "scripts/prepare-release.ts",
  "scripts/prepare-release.test.ts",
  "scripts/client-build-changed.ts",
  "scripts/client-build-changed.test.ts",
  "scripts/guard-stand-in.ts",
];

function feedsClientBuild(path: string): boolean {
  if (path === "apps/admin/src-tauri/tauri.conf.json") return true;
  return !(
    NOT_CLIENT_INPUT_FILES.includes(path) ||
    NOT_CLIENT_INPUT_DIRS.some((dir) => path.startsWith(dir))
  );
}

// The files `bun run version:*` rewrites, and where in each it writes the version.
function bumpedVersionsReplaced(
  path: string,
  text: string,
  version: string,
): string | null {
  const v = version.replaceAll(".", "\\.");
  const mark = "<release version>";
  if (path === "Cargo.toml")
    return text.replace(
      new RegExp(`^version = "${v}"$`, "m"),
      `version = "${mark}"`,
    );
  if (path === "Cargo.lock")
    // Workspace members only: a package from a registry has a `source`.
    return text
      .split("\n\n")
      .map((block) =>
        block.includes("\nsource = ")
          ? block
          : block.replace(
              new RegExp(`^version = "${v}"$`, "m"),
              `version = "${mark}"`,
            ),
      )
      .join("\n\n");
  if (path === "bun.lock")
    return text.replace(
      new RegExp(
        `("name": "(?:openpiso|@openpiso/[^"]+)",\\s*"version": ")${v}"`,
        "g",
      ),
      `$1${mark}"`,
    );
  if (
    path === "package.json" ||
    /^(apps\/[^/]+|packages\/[^/]+)\/package\.json$/.test(path) ||
    /^apps\/[^/]+\/src-tauri\/tauri\.conf\.json$/.test(path)
  )
    return text.replace(
      new RegExp(`"version": "${v}"`),
      `"version": "${mark}"`,
    );
  return null;
}

/** Whether these changes, between the releases `previousVersion` and
 *  `version`, may change the Client installer. */
export function clientBuildChanged(
  changes: FileChange[],
  previousVersion: string,
  version: string,
): boolean {
  return changes.some(({ path, before, after }) => {
    if (!feedsClientBuild(path)) return false;
    if (before === null || after === null) return true;
    const was = bumpedVersionsReplaced(path, before, previousVersion);
    return was === null || was !== bumpedVersionsReplaced(path, after, version);
  });
}

async function git(...args: string[]): Promise<string> {
  const proc = Bun.spawn(["git", ...args], { stdout: "pipe", stderr: "pipe" });
  const out = await new Response(proc.stdout).text();
  if ((await proc.exited) !== 0)
    throw new Error(
      `git ${args.join(" ")} failed: ${await new Response(proc.stderr).text()}`,
    );
  return out;
}

async function contents(rev: string, path: string): Promise<string | null> {
  const listed = await git("ls-tree", "--name-only", rev, "--", path);
  return listed.trim() ? git("show", `${rev}:${path}`) : null;
}

if (import.meta.main) {
  const [previousTag, tag] = Bun.argv.slice(2);
  if (!previousTag || !tag)
    throw new Error("Usage: client-build-changed.ts <previous-tag> <tag>");
  const paths = (
    await git(
      "diff",
      "--name-only",
      "--no-renames",
      "-z",
      previousTag,
      tag,
      "--",
    )
  )
    .split("\0")
    .filter(Boolean);
  const changes = await Promise.all(
    paths.map(async (path) => ({
      path,
      before: await contents(previousTag, path),
      after: await contents(tag, path),
    })),
  );
  const changed = clientBuildChanged(
    changes,
    previousTag.replace(/^v/, ""),
    tag.replace(/^v/, ""),
  );
  console.log(changed ? "changed" : "unchanged");
}
