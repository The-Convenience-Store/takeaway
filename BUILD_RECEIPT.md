# Build receipt

How Takeaway was built, as of the first commit of this repository.

## Built on the best of open source

Takeaway is built on open-source code, models, fonts and libraries. Each one is listed with its licence in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) and [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).

## What AI agents wrote

AI agents (Claude Code, on Claude Opus and Claude Fable models) work on this repository, directed by the owner. Their work includes:

- The look of the Mac app: the onboarding, the three versions of a note as tabs, the note list, the recorder, Settings and About.
- The clean copy view.
- Privacy defaults: usage data and error reports off until turned on, the one-time prompt after a crash, and "Report a problem" with a preview.
- `apps/takeaway-api`, all of it.
- The hosted sign-in in the Mac app (`apps/desktop-gpui/src/product/platform.rs`) and its wiring.

The commit history shows each author's share from here on.

## What a human reviewed and decided

The owner chose or approved:

- The name, accent and mark, and the app icons.
- Usage data and crash reports off by default, and how crashes are reported.
- The three versions of a note as the centre of the app.
- The backend choices. The API runs on Cloudflare Workers and stores no audio and no transcript.
- The rule that no secret is ever committed to this repository.
