# browze

One async API for browser sessions on Steel, Browserbase, Kernel and a local Chromium. Written in Rust,
with native bindings for Python and TypeScript, a command line tool and an MCP server.

browze starts a browser and gives you its CDP websocket URL. Playwright, Puppeteer or chromiumoxide
connect to that URL and do the automation. At the end, browze makes sure that the browser is closed.

=== "Python"

    ```python
    import browze_rs as bz

    async with bz.open("steel").launch(max_duration=300) as session:
        print(session.cdp_url)
    ```

=== "TypeScript"

    ```ts
    import { open } from "@phil65/browze-rs";

    await using session = await open("steel").launch({ maxDuration: 300 });
    console.log(session.cdpUrl);
    ```

=== "Command line"

    ```bash
    browze -p steel session new --max-duration 300
    ```

=== "Rust"

    ```rust
    let browsers = browze::open(ProviderKind::Steel, ClientOptions::default())?;
    let session = browsers.launch(&SessionOptions::default()).await?;
    println!("{:?}", session.cdp_url());
    session.close().await?;
    ```

| Page | |
|---|---|
| [Installation](installation.md) | start here |
| [Python](python.md), [TypeScript](typescript.md), [Rust](rust-library.md) | the library, with a complete Playwright or chromiumoxide example |
| [Command line](cli.md), [MCP server](mcp.md) | for scripts and agents |
| [Sessions](sessions.md) | every option, how sessions are closed, errors |
| [Providers](providers.md) | what each one can do, API keys, the local browser |

## Highlights

--8<-- "README.md:highlights"
