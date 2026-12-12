---
title: Using Takeaway with your AI
order: 60
summary: Let an AI agent read your meetings and suggest edits through the Takeaway command-line tool, the MCP server and the agent skill.
---

## What your AI can use

Takeaway keeps your meetings on your Mac. Three things let an AI agent work with them.

- The **Takeaway CLI** is a command called `takeaway` that an agent runs in a terminal.
- The **MCP server** gives the same meetings to any AI app that supports MCP.
- The agent skill teaches coding agents when and how to use both.

Reading meetings this way needs no account and no sign-in.

## Install the command-line tool

1. Open **Settings** and choose **Developers**.
2. Under **CLI & MCP**, find **Takeaway CLI** and select **Install**.
3. Wait for the message that says `takeaway` is ready to use.

The command goes to `~/.local/bin/takeaway`. To check that it can read your meetings, run these two commands in a terminal.

```bash
takeaway --json doctor
takeaway --json meetings list
```

Open Takeaway at least once first so your meetings exist on the Mac. After that the command works while the app is closed.

## Connect the MCP server

1. Install the command-line tool first. **Copy config** works only after that.
2. In **Developers**, next to **MCP server**, select **Copy config**.
3. Paste the configuration into your AI app's MCP settings.
4. Restart the AI app.

The configuration tells the AI app to start the server with this command.

```bash
takeaway mcp
```

## Add the agent skill

1. In **Developers**, next to **Agent skills**, select **Add skill to…**.
2. Pick one agent from the list, or choose **Install to all agents**.

The list shows Claude Code, Codex, Cursor and OpenCode. You can pick an agent only when Takeaway finds it on your Mac.

## What an agent can do

Ask your AI something like "What did we decide in the last launch meeting?" The agent searches your meetings by title, opens the right one and answers from your notes and summary. It can do the following.

- List and search meetings and folders
- Read notes, summaries, participants and action items
- Read transcripts and earlier meetings in a recurring series
- Export a meeting
- Suggest a replacement for clean notes or a memo
- Import a recording from your Mac while Takeaway is open

An imported recording uses your speech-to-text and summary settings, so its audio can go to the provider you chose. See [models.md](models.md) and [privacy.md](privacy.md).

## Review suggested edits

A suggested edit does not change the meeting. It waits as a pending edit until you decide.

1. Open the meeting in Takeaway. A banner shows the number of pending edits.
2. Select **Review clean notes** or **Review memo**.
3. Choose **Apply to summary**, **Apply to memo** or **Decline**.

## Verify webhooks

In **Developers**, under **Webhooks**, add a URL to get a POST when a meeting is done (`meeting.completed`) or its notes are written (`note.enhanced`). **Test** sends `webhook.test`.

Each request carries these headers.

- `x-takeaway-event` is the event name.
- `x-takeaway-delivery` is a unique delivery ID.
- `x-takeaway-timestamp` is the send time in Unix seconds.
- `x-takeaway-signature` is `sha256=` followed by a hex HMAC-SHA256.

The signature covers the timestamp, a dot and the raw body, so `{timestamp}.{body}`, keyed with the signing secret Takeaway shows once when you add the webhook. To check a request, compute that HMAC over the exact bytes you received and compare it with the header in constant time. Refuse requests whose timestamp is more than a few minutes old.

Builds before 11 December 2026 signed the body alone. Update a receiver that checks only the body.
