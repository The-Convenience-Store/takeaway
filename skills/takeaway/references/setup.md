# Setup

## Local CLI

Takeaway data lives on the user's computer. The CLI and the local MCP server read it without an account, sign-in, or subscription. Run `takeaway --json doctor` to check readiness, then `takeaway --json meetings list`.

Takeaway runs on a Mac. Build the CLI from a clone of the Takeaway repository.

```bash
cargo install --locked --path apps/cli
takeaway --version
```

Cargo puts the command at `~/.cargo/bin/takeaway`.

A packaged Takeaway app carries the CLI too. Open **Takeaway → Settings → Developers** and select **Install**. The command goes to `~/.local/bin/takeaway`.

Run the Takeaway desktop app once so its local database exists. The CLI works while the app is closed after that.

Use `--db-path FILE` or `TAKEAWAY_DB_PATH` when the database is outside Takeaway's default application-data location. An app run from source keeps its database at `~/.takeaway-sandbox/library.sqlite`.

## Optional local MCP

For an agent with local MCP support, start the stdio server yourself.

```bash
takeaway mcp
```

A generic client configuration looks like this.

```json
{
  "mcpServers": {
    "takeaway": {
      "command": "takeaway",
      "args": ["mcp"]
    }
  }
}
```

Restart the client after changing its MCP configuration.
