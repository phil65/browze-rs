# Installation

=== "Python"

    ```bash
    uv add browze-rs   # or: pip install browze-rs
    ```

    CPython 3.14 or newer (prebuilt `abi3` wheels). This also installs the `browze` command.

=== "TypeScript / Bun"

    ```bash
    bun add @phil65/browze-rs   # or: npm install @phil65/browze-rs
    ```

    Prebuilt native binaries for Linux, macOS and Windows.

=== "Command line & MCP"

    A binary from [GitHub Releases](https://github.com/phil65/browze-rs/releases), or:

    ```bash
    cargo install browze-cli
    ```

=== "Rust"

    ```bash
    cargo add browze   # features: local, steel, browserbase, kernel (default), schema
    ```

From source (needs [Rust](https://rustup.rs) 1.95 or newer):
`pip install "browze-rs @ git+https://github.com/phil65/browze-rs#subdirectory=crates/browze-py"`,
`cargo install --git https://github.com/phil65/browze-rs browze-cli`.

The hosted providers need an [API key](providers.md#api-keys); the local one a Chrome, Chromium, Edge or
Brave on this machine.
