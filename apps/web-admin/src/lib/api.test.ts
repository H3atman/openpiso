// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

type Api = typeof import("./api");

const fetchMock = vi.fn<typeof fetch>();

/** Answer every following request with a fresh response (a body reads once). */
function reply(body: unknown, status = 200): void {
  fetchMock.mockImplementation(async () =>
    new Response(typeof body === "string" ? body : JSON.stringify(body), { status }),
  );
}

/** The CSRF header the last request carried, or null when it sent none. */
function csrfOf(call: number): string | null {
  const init = fetchMock.mock.calls[call][1];
  return new Headers(init?.headers).get("X-CSRF-Token");
}

// The CSRF token lives in module memory, so every test starts a fresh page.
async function freshApi(): Promise<Api> {
  vi.resetModules();
  return import("./api");
}

describe("Owner Session CSRF handling", () => {
  beforeEach(() => {
    fetchMock.mockReset();
    vi.stubGlobal("fetch", fetchMock);
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("sends the login CSRF token on mutations but not on reads", async () => {
    const api = await freshApi();
    reply({ csrf_token: "csrf-1" });
    await api.ownerLogin("1234");
    reply({ ok: true });
    await api.reportHumanActivity();
    reply({});
    await api.getTheme();

    expect(csrfOf(0)).toBeNull();
    expect(csrfOf(1)).toBe("csrf-1");
    expect(csrfOf(2)).toBeNull();
    expect(fetchMock.mock.calls[1][1]?.credentials).toBe("include");
  });

  it("does not hand the CSRF token to the caller of setup or login", async () => {
    const api = await freshApi();
    reply({ csrf_token: "csrf-secret" });

    expect(await api.setupOwner("1234")).toBeUndefined();
    expect(await api.ownerLogin("1234")).toBeUndefined();
  });

  it("restores the CSRF token after a reload through session bootstrap", async () => {
    const api = await freshApi();
    reply({ configured: true, authenticated: true, csrf_token: "csrf-reloaded" });
    const session = await api.getSession();
    reply({ ok: true });
    await api.reportHumanActivity();

    expect(session).toEqual({ configured: true, authenticated: true });
    expect(csrfOf(1)).toBe("csrf-reloaded");
  });

  it("forgets the CSRF token when bootstrap finds no session", async () => {
    const api = await freshApi();
    reply({ csrf_token: "csrf-1" });
    await api.ownerLogin("1234");
    reply({ configured: true, authenticated: false });
    await api.getSession();
    reply({ ok: true });
    await api.reportHumanActivity();

    expect(csrfOf(2)).toBeNull();
  });

  it("sends logout with the CSRF token, then forgets it", async () => {
    const api = await freshApi();
    reply({ csrf_token: "csrf-1" });
    await api.ownerLogin("1234");
    reply({ ok: true });
    await api.ownerLogout();
    await api.reportHumanActivity();

    expect(csrfOf(1)).toBe("csrf-1");
    expect(csrfOf(2)).toBeNull();
  });

  it("forgets the CSRF token when the server ends the session", async () => {
    const api = await freshApi();
    reply({ csrf_token: "csrf-1" });
    await api.ownerLogin("1234");
    reply("expired", 401);
    await expect(api.getTheme()).rejects.toBeInstanceOf(api.UnauthenticatedError);
    reply({ ok: true });
    await api.reportHumanActivity();

    expect(csrfOf(2)).toBeNull();
  });

  it("sends the CSRF token on a multipart restore upload without forcing a JSON content type", async () => {
    const api = await freshApi();
    reply({ csrf_token: "csrf-1" });
    await api.ownerLogin("1234");
    reply({});
    await api.uploadBackup(new File(["-- sql"], "backup.sql"));

    const init = fetchMock.mock.calls[1][1];
    expect(csrfOf(1)).toBe("csrf-1");
    expect(init?.body).toBeInstanceOf(FormData);
    expect(new Headers(init?.headers).get("Content-Type")).toBeNull();
  });
});

describe("Screen Feed socket", () => {
  /** A stand-in for the browser WebSocket the feed opens. */
  class FakeSocket {
    static last: FakeSocket;
    readyState = 0;
    binaryType = "";
    sent: string[] = [];
    onopen: (() => void) | null = null;
    onclose: (() => void) | null = null;
    onmessage: ((event: { data: ArrayBuffer }) => Promise<void>) | null = null;
    constructor(readonly url: string) {
      FakeSocket.last = this;
    }
    send(text: string) {
      this.sent.push(text);
    }
    close() {}
    open() {
      this.readyState = 1;
      this.onopen?.();
    }
  }

  /** `[id length][PC id][JPEG]`, as the Admin sends a Screen Frame. */
  function frame(pcId: string, jpeg: string): ArrayBuffer {
    const id = new TextEncoder().encode(pcId);
    const body = new TextEncoder().encode(jpeg);
    return new Uint8Array([id.length, ...id, ...body]).buffer;
  }

  let revoked: string[];
  beforeEach(() => {
    revoked = [];
    let next = 0;
    vi.stubGlobal("WebSocket", Object.assign(FakeSocket, { OPEN: 1 }));
    URL.createObjectURL = () => `blob:${++next}`;
    URL.revokeObjectURL = (url: string) => void revoked.push(url);
  });
  afterEach(() => vi.unstubAllGlobals());

  it("reports only once open, and acknowledges each frame after it is decoded", async () => {
    const api = await freshApi();
    const shown: [string, string][] = [];
    const feed = api.openScreenFeed(
      { onFrame: (pcId, url) => shown.push([pcId, url]), onEnd: () => {} },
      async () => {},
    );
    feed.report(["pc-01"], null);
    const socket = FakeSocket.last;
    socket.open();
    feed.report(["pc-01"], "pc-02");
    socket.onmessage?.({ data: frame("pc-01", "jpeg") });
    await vi.waitFor(() => expect(socket.sent).toHaveLength(2));

    expect(socket.url).toMatch(/^ws:\/\/.*\/web-admin\/screens\/feed$/);
    expect(socket.sent).toEqual([
      JSON.stringify({ visible: ["pc-01"], enlarged: "pc-02" }),
      JSON.stringify({ ack: "pc-01" }),
    ]);
    expect(shown).toEqual([["pc-01", "blob:1"]]);
  });

  it("releases a pending frame on close and ignores its late decode", async () => {
    const api = await freshApi();
    const onFrame = vi.fn();
    let finish!: () => void;
    const decoding = new Promise<void>((resolve) => (finish = resolve));
    const feed = api.openScreenFeed({ onFrame, onEnd: vi.fn() }, () => decoding);
    const socket = FakeSocket.last;
    socket.open();
    const pending = socket.onmessage?.({ data: frame("pc-01", "jpeg") });
    feed.close();
    expect(revoked).toEqual(["blob:1"]);
    finish();
    await pending;
    expect(onFrame).not.toHaveBeenCalled();
    expect(revoked).toEqual(["blob:1"]);
    expect(socket.sent).toEqual([]);
  });

  it("keeps the last good frame per PC until replacement or remote close", async () => {
    const api = await freshApi();
    const decode = vi.fn().mockResolvedValue(undefined);
    const feed = api.openScreenFeed({ onFrame: vi.fn(), onEnd: vi.fn() }, decode);
    const socket = FakeSocket.last;
    socket.open();
    await socket.onmessage?.({ data: frame("pc-01", "first") });
    await socket.onmessage?.({ data: frame("pc-02", "second") });
    decode.mockRejectedValueOnce(new Error("bad JPEG"));
    await socket.onmessage?.({ data: frame("pc-01", "bad") });
    expect(revoked).toEqual(["blob:3"]);
    await socket.onmessage?.({ data: frame("pc-01", "replacement") });
    expect(revoked).toEqual(["blob:3", "blob:1"]);
    socket.onclose?.();
    feed.close();
    expect(revoked.sort()).toEqual(["blob:1", "blob:2", "blob:3", "blob:4"]);
  });

  it("acknowledges a frame that fails to decode but never shows it", async () => {
    const api = await freshApi();
    const shown: string[] = [];
    api.openScreenFeed(
      { onFrame: (_pcId, url) => shown.push(url), onEnd: () => {} },
      async () => {
        throw new Error("not a JPEG");
      },
    );
    const socket = FakeSocket.last;
    socket.open();
    socket.onmessage?.({ data: frame("pc-01", "garbage") });
    await vi.waitFor(() => expect(socket.sent).toHaveLength(1));

    expect(socket.sent).toEqual([JSON.stringify({ ack: "pc-01" })]);
    expect(shown).toEqual([]);
    expect(revoked).toEqual(["blob:1"]);
  });
});
