<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset=".github/assets/mark-dark.svg">
    <img src=".github/assets/mark-light.svg" width="96" height="96" alt="Takeaway mark, a ring and dot">
  </picture>
  <br>
  <a href="LICENSE"><img src="https://img.shields.io/badge/licence-AGPL--3.0--only-blue.svg" alt="AGPL-3.0-only licence"></a>
</p>

<p align="center">
  <strong>Takeaway records meetings on your Mac, with no bot in the call, and gives you the full transcript, a clean copy and short notes.<br>
  Use it straight from the download with hosted AI and nothing to set up, or run the open-source edition yourself with your own keys.</strong>
</p>

<p align="center">
  <a href="https://theconveniencestore.ai/takeaway?ref=github"><strong>Download for Mac</strong></a> ·
  <a href="https://theconveniencestore.ai/docs/takeaway"><strong>Docs</strong></a>
</p>

<p align="center">
  <a href="mailto:support@takeaway.theconveniencestore.ai">Support</a> ·
  <a href="https://x.com/AayushStack">Status</a>
</p>

<p align="center">
  <strong>Use it with your AI agents</strong><br>
  <a href="docs/guides/agents.md">Agent guide</a> ·
  <a href="docs/guides/agents.md#connect-the-mcp-server">MCP server</a>
</p>

<table>
  <tr>
    <td width="50%"><a href="https://theconveniencestore.ai/takeaway?ref=github"><picture>
      <source media="(prefers-color-scheme: dark)" srcset=".github/assets/hero-dark.webp">
      <img src=".github/assets/hero-light.webp" width="440" alt="A meeting open on the Clean notes tab, with topics, decisions and next steps, shown with sample data">
    </picture></a></td>
    <td width="50%"><picture>
      <source media="(prefers-color-scheme: dark)" srcset=".github/assets/note-dark.webp">
      <img src=".github/assets/note-light.webp" width="440" alt="A meeting note with its transcript and notes, shown with sample data">
    </picture></td>
  </tr>
  <tr>
    <td width="50%"><picture>
      <source media="(prefers-color-scheme: dark)" srcset=".github/assets/action-items-dark.webp">
      <img src=".github/assets/action-items-light.webp" width="440" alt="The Action items page with open and done follow-ups from several meetings, shown with sample data">
    </picture></td>
    <td width="50%"><picture>
      <source media="(prefers-color-scheme: dark)" srcset=".github/assets/chat-dark.webp">
      <img src=".github/assets/chat-light.webp" width="440" alt="Ask anything open on a meeting, with an answer and the transcript lines it came from, shown with sample data">
    </picture></td>
  </tr>
</table>

## What you get

- Start recording in one click, from a note, the menu bar or a shortcut. No bot joins the call.
- Get the full transcript, a clean copy and short notes when the meeting ends.
- Chat with one meeting or all of them, and see the lines an answer came from.
- Keep follow-ups in one list with action items, folders and calendar.
- Lock a note, restore an earlier version or export to PDF, TXT, Markdown or Org.
- Let your AI agents read your meetings through the MCP server, with edits you approve.

[See every feature](https://theconveniencestore.ai/takeaway?ref=github)

## Built with

- The Mac app is Rust and GPUI.
- The call audio helper is Swift.
- The hosted API runs on Cloudflare Workers.
- The command-line tool, MCP server and shared crates are Rust.

## Quick start

Build it yourself with the [Mac app README](apps/desktop-gpui/README.md).

## Hosted or self-run

| | Hosted | Self-run |
| --- | --- | --- |
| Setup time | Download and sign in | Build it yourself |
| AI keys and accounts | Hosted AI is included, nothing to set up | Bring your own keys and accounts, or use on-device models |
| Updates | Automatic and signed | You update it yourself |
| Support | By email | Through GitHub issues |
| Source access | Full source under AGPL-3.0 | Full source under AGPL-3.0 |

## Your data

- **Your library stays on your Mac.** Notes, transcripts, clean copies and recordings live in a local folder, and your keys stay in the Keychain.
- **On a hosted plan,** audio passes through our server without being stored, and notes are written by AI providers set to zero data retention.
- **Reports are yours to send.** Error reports and usage data are off until you turn them on, and a report you send is deleted after 30 days. Read [Your data and privacy](docs/guides/privacy.md).

## Contributing

Pull requests are welcome. Start with [CONTRIBUTING.md](CONTRIBUTING.md); contributors sign the [CLA](CLA.md) on their first pull request. To report a security problem, see [SECURITY.md](SECURITY.md).

Nothing merges into `staging` without Aayush's own approval on GitHub. Only Aayush merges `staging` into `main`. Agents never approve, never merge without that approval, and never push straight to either branch: open a pull request and ask Aayush.

## Licence

Copyright (C) 2026 Jino Labs. Takeaway is licensed under the GNU Affero General Public License, version 3 only (AGPL-3.0-only). You can run it, change it and host it yourself for free. If you let others use a changed version, including over a network, you must publish your changes under the same licence. Full details are in [docs/licensing.md](docs/licensing.md).
