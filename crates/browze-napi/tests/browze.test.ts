import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { existsSync, readFileSync } from "node:fs";
import { type Session, open, version } from "../index.js";

const TOKEN = "SECRET-TOKEN-123";
const SID = "5f1c3a6e-0d3e-4b7a-9a43-6a0d3c1e2b11";

type Seen = { method: string; path: string; body: any };
const seen: Seen[] = [];
let server: ReturnType<typeof Bun.serve>;
let baseUrl: string;

function steelSession(metadata: Record<string, string> = { browze: "default" }) {
  return {
    id: SID,
    createdAt: "2026-12-12T10:00:00Z",
    status: "live",
    timeout: 300000,
    websocketUrl: `wss://connect.steel.dev?sessionId=${SID}&token=${TOKEN}`,
    debugUrl: `https://api.steel.dev/v1/sessions/${SID}/player?token=${TOKEN}`,
    metadata,
  };
}

beforeAll(() => {
  server = Bun.serve({
    port: 0,
    async fetch(req) {
      const url = new URL(req.url);
      const body: any = req.method === "POST" ? await req.json().catch(() => null) : null;
      seen.push({ method: req.method, path: url.pathname, body });
      if (req.method === "POST" && url.pathname === "/v1/sessions") {
        return Response.json(steelSession(body?.metadata ?? {}), { status: 201 });
      }
      if (req.method === "POST" && url.pathname.endsWith("/release")) {
        return Response.json({ success: true, message: "ok" });
      }
      if (req.method === "GET" && url.pathname === "/v1/sessions") {
        return Response.json({ sessions: [steelSession()], nextCursor: null });
      }
      if (req.method === "GET" && url.pathname === `/v1/sessions/${SID}`) {
        return Response.json(steelSession());
      }
      return Response.json({ message: "not found" }, { status: 404 });
    },
  });
  baseUrl = `http://127.0.0.1:${server.port}`;
});

afterAll(() => server.stop(true));

const releases = () => seen.filter((s) => s.path.endsWith("/release")).length;
const browsers = () => open("steel", { baseUrl, apiKey: "k" });

async function waitFor(cond: () => boolean, ms = 3000): Promise<boolean> {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (cond()) return true;
    await Bun.sleep(20);
  }
  return cond();
}

describe("steel (mocked)", () => {
  test("version and capabilities", () => {
    expect(version()).toMatch(/^\d+\.\d+\.\d+/);
    const b = browsers();
    expect(b.provider).toBe("steel");
    expect(b.capabilities.idleTimeout).toBe(true);
    expect(b.capabilities.startUrl).toBe(false);
  });

  test("await using closes the session", async () => {
    const before = releases();
    const b = browsers();
    let id = "";
    {
      await using session = await b.launch({
        maxDuration: 120,
        viewport: { width: 800, height: 600 },
        labels: { team: "a" },
      });
      id = session.id;
      expect(session.cdpUrl).toContain(TOKEN);
      expect(session.owned).toBe(true);
      expect(JSON.stringify(session)).not.toContain(TOKEN);
      expect(JSON.stringify(session.toObject(true))).toContain(TOKEN);
    }
    expect(id).toBe(SID);
    expect(releases()).toBe(before + 1);
    const created = seen.filter((s) => s.method === "POST" && s.path === "/v1/sessions").at(-1)!;
    expect(created.body.timeout).toBe(120000);
    expect(created.body.metadata).toEqual({ browze: "default", team: "a" });
  });

  test("close is idempotent", async () => {
    const before = releases();
    const session = await browsers().launch();
    await session.close();
    await session.close();
    expect(session.closed).toBe(true);
    expect(releases()).toBe(before + 1);
  });

  test("unsupported options reject before any request", async () => {
    const posts = seen.filter((s) => s.method === "POST").length;
    const b = browsers();
    await expect(b.launch({ startUrl: "https://example.com" })).rejects.toThrow("[unsupported]");
    expect(() => b.validate({ keepAlive: false })).toThrow("[unsupported]");
    await expect(b.launch({ region: "mars-1" })).rejects.toThrow("[invalid_option]");
    await expect(b.launch({ proxy: { type: "teleport" } as any })).rejects.toThrow("proxy");
    await expect(b.launch({ proxy: { type: "managed", countryCode: "DE" } as any })).rejects.toThrow("unknown field");
    expect(seen.filter((s) => s.method === "POST").length).toBe(posts);
  });

  test("unknown options reject before any request", async () => {
    const requests = seen.length;
    const b = browsers();
    await expect(async () => b.launch({ max_duration: 60 } as any)).toThrow("unknown option 'max_duration'");
    await expect(async () => b.createSession({ profile_id: "p" } as any)).toThrow("unknown option");
    await expect(async () => b.listSessions({ label: {} } as any)).toThrow("unknown option 'label'");
    expect(() => b.validate({ start_url: "https://example.com" } as any)).toThrow("unknown option");
    expect(() => open("steel", { base_url: baseUrl, apiKey: "k" } as any)).toThrow("unknown option 'base_url'");
    expect(seen.length).toBe(requests);
  });

  test("every documented option is known", async () => {
    const types = readFileSync(new URL("../index.d.ts", import.meta.url), "utf8");
    const unset = (name: string) => {
      const body = types.split(`export interface ${name} {`)[1].split("\n}")[0];
      const keys = [...body.matchAll(/^ {2}(\w+)\??:/gm)].map((m) => [m[1], undefined]);
      expect(keys.length).toBeGreaterThan(2);
      return Object.fromEntries(keys);
    };
    const b = open("steel", { ...unset("ClientOptions"), baseUrl, apiKey: "k" });
    b.validate(unset("SessionOptions"));
    expect(await b.listSessions(unset("ListFilter"))).toHaveLength(1);
  });

  test("proxy and extra", async () => {
    const b = browsers();
    await using _ = await b.launch({ proxy: { type: "managed", country: "de" }, extra: { blockAds: true } });
    const created = seen.filter((s) => s.method === "POST" && s.path === "/v1/sessions").at(-1)!;
    expect(created.body.useProxy).toEqual({ geolocation: { country: "DE" } });
    expect(created.body.blockAds).toBe(true);
  });

  test("list and reap", async () => {
    const before = releases();
    const b = browsers();
    const list = await b.listSessions({ labels: { browze: "default" } });
    expect(list.map((s) => s.id)).toEqual([SID]);
    expect(list[0].owned).toBe(false);
    expect(await b.reap()).toEqual([SID]);
    expect(releases()).toBe(before + 1);
  });

  test("numbers that are no whole number in range reject", async () => {
    const requests = seen.length;
    const b = browsers();
    for (const width of [-1, 1280.5, 2 ** 32, Number.NaN]) {
      await expect(b.launch({ viewport: { width, height: 600 } })).rejects.toThrow("viewport.width");
    }
    await expect(b.listSessions({ limit: -1 })).rejects.toThrow("limit");
    expect(seen.length).toBe(requests);
  });

  test("errors carry their kind", async () => {
    const b = browsers();
    await expect(b.getSession("missing")).rejects.toThrow("[not_found]");
    await expect(b.createProfile("x")).rejects.toThrow("[unsupported]");
    expect(() => open("browserbase", { baseUrl: "http://127.0.0.1:9" })).toThrow("[config]");
  });

  test("a collected open session is closed", async () => {
    const before = releases();
    await (async () => {
      await browsers().launch();
    })();
    for (let i = 0; i < 20 && releases() === before; i++) {
      Bun.gc(true);
      await Bun.sleep(50);
    }
    expect(releases()).toBe(before + 1);
  });
});

function findChrome(): string | undefined {
  if (process.env.CHROME_PATH && existsSync(process.env.CHROME_PATH)) return process.env.CHROME_PATH;
  for (const name of ["google-chrome-stable", "google-chrome", "chromium", "chromium-browser", "chrome"]) {
    const found = Bun.which(name);
    if (found) return found;
  }
  return undefined;
}

function alive(pid: number): boolean {
  try {
    process.kill(pid, 0);
  } catch {
    return false;
  }
  const stat = `/proc/${pid}/stat`;
  if (existsSync(stat)) {
    const state = require("node:fs").readFileSync(stat, "utf8").split(")").at(-1).trim()[0];
    return state !== "Z";
  }
  return true;
}

describe("local", () => {
  const chrome = findChrome();
  test.skipIf(!chrome || process.platform === "win32")("browser lives with its session", async () => {
    const b = open("local", { noSandbox: true, launchTimeout: 60 });
    let pid = 0;
    {
      await using session: Session = await b.launch({ viewport: { width: 800, height: 600 } });
      expect(session.cdpUrl).toStartWith("ws://127.0.0.1:");
      pid = session.raw.pid;
      expect(alive(pid)).toBe(true);
      expect((await b.listSessions()).map((s) => s.id)).toEqual([session.id]);
    }
    expect(await waitFor(() => !alive(pid), 5000)).toBe(true);
    // A cold browser start on a CI runner plus the wait above exceed bun's 5 s default.
  }, 90_000);
});
