---
title: Troubleshooting
order: 80
summary: Fix missing permissions, a transcript that does not appear, and the update screen, and send us a report when something goes wrong.
---

## Microphone or system audio is not allowed

Takeaway records your voice and everyone else on the call. It needs **Microphone** and **System audio** access to do that.

1. Open the **Takeaway** menu and choose **Settings**.
2. Open **Permissions**.
3. Find the row with a red name and a warning icon, then press the arrow button on that row.
4. Approve the request from macOS. If macOS has already asked you once, Takeaway opens System Settings so you can turn Takeaway on there.
5. Return to Takeaway. The row shows a check mark.

## No transcript appears

Takeaway needs a transcription provider before it can write a transcript. When none is set, the app shows **Transcription provider needed**.

1. Press **Add** on that message, or open **Settings** and choose **Transcription**.
2. Under **Configure providers**, set up a provider. Some providers ask for an **API key**.

If the app shows **Language model needed**, the transcript works but the summary has no model to write it. Press **Add**, or open **Settings** and choose **Intelligence**. See [Models](models.md) for the choices. On-device models can take a few minutes to warm up before summary text appears.

The transcript area of a note tells you what to do next.

- **Transcription failed**. Press **Re-transcribe**.
- **Audio available**. Press **Re-transcribe** or **Upload transcript**.
- **No transcript available**. Press **Upload audio** or **Upload transcript**.

## Takeaway needs an update

On opening, the app may show **Takeaway needs an update**. This means a later version of Takeaway has already opened your data, and the version you are running cannot read it. Your data is left unchanged.

1. Press **Quit**.
2. Install the latest version of Takeaway from the website.
3. Open Takeaway again.

The same screen has **Copy details** and **Report this on GitHub** if you want to tell us about it.

## An update does not download

If you see **The update download failed**, press **Retry** on that message.

## Report a problem

1. Open the **Help** menu and choose **Report a problem**. The **Privacy** page of Settings opens.
2. Under **Report a problem**, describe what went wrong.
3. Read the box below your words. It shows everything the report holds.
4. Press **Send**. Nothing is sent until you do.

When the report goes through you see **Sent. Thank you.**

If the app closes by itself, the next launch says **Takeaway quit unexpectedly.** Choose **Send** to share a report of the crash, **Don't send** to skip it, or **Always send** to share these reports every time. The report has no meeting content. You can change this later with **Share error reports** on the **Privacy** page. See [Privacy](privacy.md) for what leaves your Mac.
