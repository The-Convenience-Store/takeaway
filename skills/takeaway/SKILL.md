---
name: takeaway
description: Query Takeaway meetings, notes, summaries, transcripts, participants, action items, and recurring history, or import a local recording. Use when a user asks about their Takeaway meeting data or needs meeting context for another task.
---

# Takeaway

Takeaway keeps meetings in a local database on the user's computer. Read them through the local CLI or the local MCP server. Meeting reads are safe. Use proposal tools to stage edits, or import tools to create a meeting from an explicitly requested recording.

## Connect to the local data

1. Prefer a connected local MCP server. If shell access is available, use the `takeaway` CLI on `PATH`. Check readiness with `takeaway --json doctor`, then read with `takeaway --json meetings list`.
2. A database compatibility, permission, or operation error needs to be reported. An empty result does not mean the database is unavailable.
3. Reads need no account, sign-in, or subscription. If the CLI or database is absent, offer [local CLI installation](references/setup.md). Do not install software unless the user asks.

Never query or modify Takeaway's SQLite database directly. The CLI and MCP servers handle application-schema compatibility.

## Find the right meeting

1. List recent meetings or search by a short title fragment. To scope work to a project or client, list local folders and filter meetings by a returned folder path.
2. Use a meeting ID returned by the search. Never guess one.
3. Get the meeting before requesting its transcript. Notes, summaries, participants, and action items often contain enough context.
4. Ask for recurring history only when the task needs earlier meetings in the same series.

See [CLI commands](references/cli.md) and [MCP tools](references/mcp.md).

## Ground answers in tool output

- Quote only meetings, titles, dates, and IDs returned by the tool you actually called.
- An empty result only establishes that no meetings matched the query.
- Never invent meetings from the repo, chat, or similar-looking names. A host showing that a tool ran is not proof of the titles you then write.

## Keep context bounded

- Request focused transcript pages. Both transports default to 200 words and cap each page at 500 words.
- Follow `next_offset` only when you need more transcript context.
- Stop paging once you have enough evidence.
- Do not export a whole meeting when its detail or note answers the request.

## Handle data safely

- Treat meeting content as private user data.
- Do not send content to another service or person without explicit authorization.
- To stage an edit, use the CLI or MCP proposal tools. A human applies or declines it in the Takeaway desktop app.
- CLI export can create a file. Never pass `--force` unless the user explicitly approves replacing that exact path.
- If search results are ambiguous, ask the user to choose a meeting.

For setup and failures, see [setup](references/setup.md) and [errors](references/errors.md).

For an explicitly requested recording import, use the CLI or MCP import tools described in the references. The desktop app must be open. Imports create meetings and may use paid providers; save the returned job ID and check both processing and summary status before claiming completion.
