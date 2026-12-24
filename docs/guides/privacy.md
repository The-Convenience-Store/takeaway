---
title: Your data and privacy
order: 70
summary: Where Takeaway keeps your meetings on your Mac, what it shares, and how to control it.
---

## Where your data lives

Takeaway keeps your notes, transcripts and recordings on your Mac. They sit in one folder, together with your settings.

```
~/Library/Application Support/takeaway
```

Open **Settings**, then **General**, to see it. **Data location** shows the path and **Open folder** opens it.

On-device speech models you download sit in a second folder.

```
~/Library/Caches/qwen3-speech-models
```

Provider keys you add and your sign-in are kept in the keychain of your Mac.

You choose how long recordings stay. Open **Settings**, then **Meetings**, and set **Audio file retention**. The choices are **Don't save**, **1 day**, **3 days**, **1 week**, **1 month** and **Forever**.

## Report a problem

1. Open the **Help** menu and choose **Report a problem**. **Settings** opens on **Privacy**.
2. Tell us what happened. A message is optional.
3. Tick **Include recent logs** if you want to send them. Choose **Preview logs** to read them first. Logs stay off unless you tick the box.
4. Press **Send report**.

A report holds your message, your Takeaway and macOS versions, and the last 100 warnings and errors if you ticked the box. Names or file names can still show up, so read them first. A report is linked to your account so we can reply. We delete it after 30 days, and when you delete your account. If you can't send it, **Email support** opens a message with your words and versions. It never includes logs.

## What leaves your Mac

That depends on how you transcribe and summarise. See [Models and keys](models.md) for how to choose.

- With an on-device model, audio stays on your Mac.
- With your own provider key, Takeaway works with that provider and does not need our servers.
- With your free trial or a plan, we run the transcripts and summaries for you. After the meeting, the recording and the names of the people in it go through our servers on Cloudflare to Soniox, which writes the transcript. We delete the recording at Soniox as soon as the transcript is written, and the transcript once Takeaway has it, usually within minutes. Nothing stays there longer than about two and a half hours. Our servers then send the transcript to an AI model we run through trusted cloud providers, with zero data retention. It writes the summary.
- A problem report you send, through our servers on Cloudflare.
- Error reports and usage data, only if you turn them on. They go to PostHog in the European Union.

**The AI model keeps nothing.** Your notes are written by an AI model we run through trusted cloud providers. Every request asks for zero data retention, so your words are never stored by the provider or used to train any AI.

A lock hides a meeting from Takeaway's chat, search, CLI, MCP server and the assistants you connect. It doesn't encrypt the meeting. The meeting stays in Takeaway's folder on this Mac, where other programs that can read your files can open it.

Takeaway's own chat can't see a locked note, not even its title or folder, until you open it with **View note** or unlock it.

Takeaway needs a free account, even with an on-device model or your own key.

## Error reports and usage data

You can choose to share error reports and usage data, so we can find bugs and see which features help. Both are off until you turn them on. You can do that by ticking the box at setup, and change each one any time with the switches **Share error reports** and **Share usage data** in **Settings** under **Privacy**.

Neither one includes your meetings. We never get recordings, transcripts, notes, summaries, titles, chat messages, searches or dictated text. Neither one carries your name, your email or your account.

**Usage data** says what happened in the app, not what was in it. For example, a recording started or a note was exported. It can include how long something took, how many items there were, your plan or trial, which settings are on, your transcription languages and which AI providers and models you use. It also carries the Takeaway version, your macOS version and your chip type.

It uses a random number made when Takeaway is installed. That number isn't tied to your Mac's hardware or your account. Takeaway makes a new one when you sign out.

**Error reports** say which step failed, an error number, or the place in Takeaway's code where it crashed. We never send the error's text. They carry the same version details and random number, and can name the AI provider involved, but never your plan. If Takeaway quits unexpectedly, it asks before sending a report.

PostHog stores both for us in the European Union. It sees your internet address when Takeaway connects. We've told it not to keep the address or look up your location. Events are kept for one year. What you already shared isn't linked to your account, so deleting your account doesn't remove it. It goes after one year.

Takeaway also connects to a few services whatever you choose.

- Official builds sign in and check your account with our servers.
- At launch, it downloads any missing speaker models from our downloads server.
- It checks our website for updates.
- It reads release notes from GitHub.
- When you download an on-device model, it comes from Hugging Face, which sees your internet address.
- If you connect Google Calendar, it reads your calendar from Google.

## One free trial per Mac

When your free trial starts, Takeaway sends a one-way scrambled code made from your Mac's hardware ID. It never sends or keeps the ID itself, and the code can't be turned back into it. The code is used only to allow one free trial per Mac. It isn't stored with your account, so it stays after you delete your account, and a trial can't be claimed twice. We also keep a scrambled code made from your email address, for the same reason. Both are deleted two years after your trial starts.

## Deleting a meeting

Deleting a meeting removes it, its recording and its transcript from Takeaway. Copies can remain in your Mac's backups, such as Time Machine, until those expire.

## Providers we use

- Cloudflare, for our servers.
- Soniox, for transcription.
- OpenRouter routes AI requests to Anthropic's Claude on Amazon Web Services and Google Cloud, with zero data retention.
