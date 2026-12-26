# MCP server

`browze mcp` is a [Model Context Protocol](https://modelcontextprotocol.io) server on stdio, with which an
agent starts and closes browsers. A browser automation tool then connects to the CDP URL.

```json
{
  "mcpServers": {
    "browze": {
      "command": "browze",
      "args": ["--provider", "steel", "mcp"],
      "env": { "STEEL_API_KEY": "..." }
    }
  }
}
```

One server is for one provider. The [options of every command](cli.md#options-of-every-command) work here
too.

| Tool | Parameters | |
|---|---|---|
| `capabilities` | | the provider and what it can do |
| `create_session` | `options`, `keep` | returns the id, the CDP URL and the live-view URL |
| `get_session` | `id`, `reveal` | |
| `list_sessions` | `all`, `labels`, `limit`, `reveal` | active sessions, or all of them |
| `close_session` | `id` | |
| `close_all_sessions` | `labels`, `all` | the sessions of this client, those with the labels, or every one of the account |
| `live_view_url` | `id`, `read_only` | a URL to watch the browser |
| `list_profiles` | | |
| `ensure_profile` | `name` | the profile with this name, created if it is missing |

`options` has the names of the [command line flags](sessions.md#options) with underscores, for example
`{"max_duration": 600, "viewport": "1280x720", "labels": ["job=crawl"]}`.

The sessions an agent has created are closed when the server stops, except those created with
`keep: true` (hosted providers only: a local browser always stops with the server). The CDP and live-view URLs contain access tokens, so only `create_session` and
`live_view_url` return them; the others need `reveal: true`.
