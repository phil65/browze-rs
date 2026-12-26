# browze-rs (TypeScript / Bun / Node)

Native bindings for [browze](https://github.com/phil65/browze-rs): one API for browser
sessions on **Steel**, **Browserbase**, **Kernel** and a **local Chromium**. It manages sessions
only (create, CDP URL, live view, list, close, profiles); hand `session.cdpUrl` to Playwright,
Puppeteer or any CDP client.

```bash
bun add @phil65/browze-rs   # or: npm install @phil65/browze-rs
```

```ts
import { open } from "@phil65/browze-rs";
import { chromium } from "playwright";

const browsers = open("steel"); // STEEL_API_KEY from the environment; or open("local")
{
  await using session = await browsers.launch({ maxDuration: 300, viewport: { width: 1280, height: 720 } });
  const browser = await chromium.connectOverCDP(session.cdpUrl!);
  const page = browser.contexts()[0]?.pages()[0] ?? (await browser.newPage());
  await page.goto("https://example.com");
  console.log(await page.title());
} // `await using` closed the session here
```

- An option the provider cannot honour rejects with an `[unsupported] ...` error before anything
  is started.
- A session that is garbage-collected while open is closed, with a warning on stderr.
  `session.detach()` keeps it running on purpose.
- A local browser never outlives the process.
- `JSON.stringify(session)` redacts the CDP and live-view URLs; `session.toObject(true)` reveals
  them.

See the [main README](https://github.com/phil65/browze-rs#readme) for the providers, their
capabilities and the CLI.
