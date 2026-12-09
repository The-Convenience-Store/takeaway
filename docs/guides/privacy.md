---
title: Your data and privacy
order: 70
summary: Where Takeaway keeps your meetings on your Mac, what it shares, and how to control it.
---

## Where your data lives

Takeaway keeps your notes, transcripts and recordings on your Mac. They sit in one folder, together with your settings and any on-device models you download.

```
~/Library/Application Support/takeaway
```

Open **Settings**, then **General**, to see it. **Data location** shows the path and **Open folder** opens it.

Provider keys you add and your sign-in are kept in the keychain of your Mac.

You choose how long recordings stay. Open **Settings**, then **Meetings**, and set **Audio file retention**. The choices are **Don't save**, **1 day**, **3 days**, **1 week**, **1 month** and **Forever**.

## Usage data and error reports

Both are off until you turn them on.

1. Open **Settings**.
2. Choose **Privacy**.
3. Turn on **Share usage data**, **Share error reports**, or both.

Usage data covers actions in the app, such as opening it or finishing a recording. Error reports are cleaned before they are sent. Email addresses, IP addresses, IDs, secrets and the path of your home folder are removed from the report. The error service still sees the internet address the report comes from, as any web service does.

You can turn either switch off again at any time.

## After a crash

If Takeaway quits unexpectedly while **Share error reports** is off, nothing is sent. The next time you open Takeaway, it asks you once what to do with the cleaned report. The report has no meeting content.

- **Send** sends that one report.
- **Don't send** discards it.
- **Always send** sends it and turns on **Share error reports**.

## Report a problem

You can send a report yourself, whatever the switches say.

1. Open the **Help** menu and choose **Report a problem**. **Settings** opens on **Privacy**.
2. Type what went wrong.
3. Read the preview under your text. It shows everything the report holds. That is your words, the Takeaway version and build, your macOS version, your processor type and the recent app log with personal details removed.
4. Press **Send**.

When it goes through, you see **Sent. Thank you.** If you see **This build can't send reports.**, the **Send** button is off.

## What leaves your Mac

That depends on how you transcribe and summarise. See [models.md](models.md) for how to choose.

- With an on-device model, audio stays on your Mac.
- With your own provider key, Takeaway works with that provider and does not need our servers.
- When you sign in, we run the transcripts and summaries for you. After the meeting, the recording and the names of the people in it go through our servers on Cloudflare to Soniox, which writes the transcript. Soniox deletes the recording and the transcript before our servers answer. The transcript then goes through OpenRouter to Anthropic's Claude, which writes the summary.

Takeaway also connects to a few services whatever you choose.

- It checks our website for updates.
- It reads release notes from GitHub.
- When you download an on-device model, it comes from Hugging Face, which sees your internet address.
- When you sign in with Google, it reads your calendar from Google.
- Usage data goes to PostHog and error reports to Sentry, only when you turn them on.

## Deleting a meeting

Deleting a meeting removes it, its recording and its transcript from Takeaway. Copies can remain in your Mac's backups, such as Time Machine, until those expire.

Signing in is your choice. You can skip it and pick a provider in **Settings** instead.
