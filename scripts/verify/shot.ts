// One headless-Chrome session over raw CDP against the owner web admin; run via
// `scripts/verify/openpiso-run.sh run -- bun scripts/verify/shot.ts <cookie jar> <step> <arg> [<step> <arg>...]`.
//
// Steps (each takes one argument, run in order):
//   goto <path>      navigate to http://127.0.0.1:8080<path>
//   wait <text>      the page contains <text> and has stopped changing
//   click <selector> real mouse click on the first element matching the CSS selector
//   shot <name>      PNG to $OPENPISO_RUN_DIR/out/<name>.png, mouse parked off the page first
//   text <name>      the page's visible text to $OPENPISO_RUN_DIR/out/<name>.txt
//   viewport <WxH>   resize the page, e.g. 360x780 (narrower than 768 is a phone)
//   scroll <selector> scroll the first element matching the selector into view
//   until <js>       the JS expression is truthy (polled; page stays open)
//   run <bash>       a bash command that must exit 0 (e.g. an Admin-side check)
//   preload <js>     run <js> in every page before its own scripts (put it before goto)
//   window <state>   minimized or normal; minimizing really hides the page (visibilitychange)
//   json <name>      window.__evidence as JSON to $OPENPISO_RUN_DIR/out/<name>.json
// The cookie jar is curl's (-c) file holding the op_owner cookie. A step that
// times out, or fails, exits 1 naming the step.
import { Glob } from "bun";

const base = "http://127.0.0.1:8080";
const port = 9222;
const stepTimeoutMs = 20_000;
const settledMs = 600;
const out = `${process.env.OPENPISO_RUN_DIR ?? fail("run via openpiso-run.sh")}/out`;

const [jarPath, ...stepArgs] = process.argv.slice(2);
if (!jarPath || stepArgs.length === 0 || stepArgs.length % 2 !== 0) {
  fail("usage: bun shot.ts <cookie jar> <goto|wait|click|shot|text> <arg> ...");
}

type Reply = { id: number; result?: unknown; error?: { message: string } };
type Target = { type: string; webSocketDebuggerUrl: string };
type EvalResult = { result: { value: unknown }; exceptionDetails?: { text: string } };

function fail(message: string): never {
  console.error(message);
  process.exit(1);
}

// The newest Playwright headless shell, by revision number.
async function findChrome(): Promise<string> {
  const glob = new Glob("chromium_headless_shell-*/*/chrome-headless-shell");
  const found: string[] = [];
  for await (const path of glob.scan({ cwd: `${process.env.HOME}/.cache/ms-playwright`, absolute: true })) {
    found.push(path);
  }
  found.sort((a, b) => a.localeCompare(b, undefined, { numeric: true }));
  return found.pop() ?? fail("no headless browser: bunx playwright install chromium-headless-shell");
}

// The op_owner value from curl's Netscape cookie jar (HttpOnly lines carry a comment prefix).
async function ownerCookie(): Promise<string> {
  const lines = (await Bun.file(jarPath).text()).split("\n");
  const fields = lines.map((line) => line.split("\t")).find((f) => f[5] === "op_owner");
  return fields?.[6] ?? fail(`no op_owner cookie in ${jarPath}`);
}

const chrome = Bun.spawn(
  [
    await findChrome(),
    "--no-sandbox",
    "--disable-gpu",
    "--disable-dev-shm-usage",
    `--remote-debugging-port=${port}`,
    `--user-data-dir=${process.env.OPENPISO_RUN_DIR}/chrome-profile`,
    "about:blank",
  ],
  { stdout: "ignore", stderr: "ignore" },
);

// Polls the debugging endpoint until the first page target shows up.
async function pageTarget(): Promise<Target> {
  for (let i = 0; i < 100; i++) {
    try {
      const targets = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()) as Target[];
      const page = targets.find((t) => t.type === "page");
      if (page) return page;
    } catch {
      // Chrome is not listening yet.
    }
    await Bun.sleep(100);
  }
  return fail("Chrome did not open a page target");
}

const ws = new WebSocket((await pageTarget()).webSocketDebuggerUrl);
await new Promise((resolve) => {
  ws.onopen = resolve;
});
let nextId = 1;
const pending = new Map<number, (reply: Reply) => void>();
ws.onmessage = (event) => {
  const reply = JSON.parse(String(event.data)) as Reply;
  pending.get(reply.id)?.(reply);
};

// One CDP call; rejects with the protocol's error message.
function send<T>(method: string, params: object = {}): Promise<T> {
  return new Promise((resolve, reject) => {
    const id = nextId++;
    pending.set(id, (reply) => {
      if (reply.error) reject(new Error(`${method}: ${reply.error.message}`));
      else resolve(reply.result as T);
    });
    ws.send(JSON.stringify({ id, method, params }));
  });
}

// Runs a JS expression in the page and returns its value; a thrown error rejects.
async function evaluate<T>(expression: string): Promise<T> {
  const r = await send<EvalResult>("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
  if (r.exceptionDetails) throw new Error(r.exceptionDetails.text);
  return r.result.value as T;
}

const textExpression = "document.body.innerText";

// Settled: <text> is on the page and the page text has not changed for settledMs.
async function waitSettled(text: string): Promise<void> {
  const deadline = Date.now() + stepTimeoutMs;
  let last = "";
  let stableSince = 0;
  while (Date.now() < deadline) {
    // A page mid-navigation has no body yet; that is "not settled", not a failure.
    const current = await evaluate<string>(textExpression).catch(() => "");
    if (current.includes(text) && current === last) {
      stableSince ||= Date.now();
      if (Date.now() - stableSince >= settledMs) return;
    } else stableSince = 0;
    last = current;
    await Bun.sleep(100);
  }
  throw new Error(`timed out; page text starts: ${last.slice(0, 300).replace(/\n/g, " | ")}`);
}

// Polls a JS expression until it is truthy.
async function until(expression: string): Promise<void> {
  const deadline = Date.now() + stepTimeoutMs;
  while (Date.now() < deadline) {
    if (await evaluate<unknown>(expression).catch(() => false)) return;
    await Bun.sleep(100);
  }
  throw new Error("timed out; still falsy");
}

// A real mouse click at the centre of the first element matching the selector,
// once that point hits the element and has stayed put for one poll (layout
// can still be moving after a navigation or viewport change).
async function click(selector: string): Promise<void> {
  const deadline = Date.now() + stepTimeoutMs;
  const find = `(() => {
    const el = document.querySelector(${JSON.stringify(selector)});
    if (!el) return null;
    el.scrollIntoView({ block: "center" });
    const b = el.getBoundingClientRect();
    const at = { x: b.x + b.width / 2, y: b.y + b.height / 2 };
    return el.contains(document.elementFromPoint(at.x, at.y)) ? at : null;
  })()`;
  let at: { x: number; y: number } | null = null;
  let seen: { x: number; y: number } | null = null;
  while (!at && Date.now() < deadline) {
    const found = await evaluate<{ x: number; y: number } | null>(find);
    if (found && seen && found.x === seen.x && found.y === seen.y) at = found;
    else {
      seen = found;
      await Bun.sleep(100);
    }
  }
  if (!at) throw new Error("timed out; no element matches");
  for (const type of ["mouseMoved", "mousePressed", "mouseReleased"]) {
    await send("Input.dispatchMouseEvent", { type, ...at, button: "left", clickCount: 1 });
  }
}

async function run(step: string, arg: string): Promise<void> {
  switch (step) {
    case "goto":
      await send("Page.navigate", { url: `${base}${arg}` });
      return;
    case "wait":
      return waitSettled(arg);
    case "click":
      return click(arg);
    case "shot": {
      await send("Input.dispatchMouseEvent", { type: "mouseMoved", x: -1, y: -1 });
      const { data } = await send<{ data: string }>("Page.captureScreenshot", { format: "png" });
      await Bun.write(`${out}/${arg}.png`, Buffer.from(data, "base64"));
      console.log(`saved ${out}/${arg}.png`);
      return;
    }
    case "viewport": {
      const [width, height] = arg.split("x").map(Number);
      await send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: width < 768 });
      // The override applies asynchronously; a click right after it would
      // aim at the old layout.
      return until(`window.innerWidth === ${width} && window.innerHeight === ${height}`);
    }
    case "scroll":
      return until(`(() => {
        const el = document.querySelector(${JSON.stringify(arg)});
        el?.scrollIntoView({ block: "center" });
        return Boolean(el);
      })()`);
    case "until":
      return until(arg);
    case "run": {
      const child = Bun.spawn(["bash", "-c", arg], { stdout: "inherit", stderr: "inherit" });
      if ((await child.exited) !== 0) throw new Error("command failed");
      return;
    }
    case "preload":
      await send("Page.addScriptToEvaluateOnNewDocument", { source: arg });
      return;
    case "window": {
      const { windowId } = await send<{ windowId: number }>("Browser.getWindowForTarget");
      await send("Browser.setWindowBounds", { windowId, bounds: { windowState: arg } });
      return;
    }
    case "json":
      await Bun.write(`${out}/${arg}.json`, JSON.stringify(await evaluate<unknown>("window.__evidence"), null, 2));
      console.log(`saved ${out}/${arg}.json`);
      return;
    case "text":
      await Bun.write(`${out}/${arg}.txt`, await evaluate<string>(textExpression));
      console.log(`saved ${out}/${arg}.txt`);
      return;
    default:
      throw new Error("unknown step");
  }
}

let failure = "";
try {
  await send("Page.enable");
  await send("Network.enable");
  await send("Emulation.setDeviceMetricsOverride", { width: 1280, height: 1500, deviceScaleFactor: 1, mobile: false });
  await send("Network.setCookie", { name: "op_owner", value: await ownerCookie(), url: base, httpOnly: true });
  for (let i = 0; i < stepArgs.length; i += 2) {
    const [step, arg] = [stepArgs[i], stepArgs[i + 1]];
    try {
      await run(step, arg);
    } catch (error) {
      failure = `step failed: ${step} ${arg}: ${error instanceof Error ? error.message : String(error)}`;
      break;
    }
  }
} finally {
  ws.close();
  chrome.kill();
}
if (failure) fail(failure);
