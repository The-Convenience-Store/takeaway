# Takeaway meeting capture helper

`takeaway-meeting-capture` records a meeting's microphone and call audio on one host clock for
Takeaway's native meeting engine (`crates/audio-actual/src/native_meeting`). Where the helper sits
beside the app's executable, the Mac app records every two-track capture of the Mac's current
default input with it. A named microphone, onboarding's system-audio capture and an app without the
helper use the app's in-process engine. `apps/desktop-gpui/packaging/prepare-meeting-helpers.mjs`
builds the helper for a bundle, and `bundle.py --meeting-helpers` puts it in the app.
`TAKEAWAY_MEETING_CAPTURE_HELPER` points a run at a helper you built yourself. The app never picks
up `.build` output on its own, so a stale helper there cannot change the recording engine.

- The call track is a Core Audio process tap of the confirmed call's app and its helper processes,
  or of the whole Mac except the helper when no single call is confirmed. A re-opened capture taps
  exactly the app it confirmed and never broadens to the whole Mac.
- The microphone is the Mac's default input. Voice processing runs on speakers and not on
  headphones; the mode is reported so Takeaway never cancels echo a second time. The helper never
  changes the default input and never prompts for permission.
- Both tracks are 48 kHz mono float CAF files in Takeaway's staging directory, placed by host time.
  Device clock drift stays within tolerance, converters are primed and drained, paused audio is
  removed before resampling, and pauses, late starts and device gaps are silence. Device changes
  rebuild the tap or microphone instead of ending the recording. The microphone follows a new
  default input even when AVAudioEngine doesn't report it, and is rebuilt when its buffers stop
  arriving; silent buffers still count as arriving. A plain microphone stays where AVAudioEngine
  binds it, often a private aggregate of the default input and output, and is rebuilt as soon as
  the engine moves it to another input or rate, as an output change can.
- Accessibility reads Zoom, Meet in Chromium browsers, Teams and Webex windows for one confirmed
  call and visible roster rows. No app has shown a speaking signal, so observations never carry one.

## Build and test

Requires macOS 15+ and Xcode command-line tools. Tests use generated PCM and fake Core Audio
backends; set `CI=1` to skip the few that touch the audio engine of a real Mac.

```sh
swift build -c release --package-path tools/meeting-capture --product takeaway-meeting-capture
CI=1 swift test --package-path tools/meeting-capture
```

## Protocol

```
takeaway-meeting-capture version | calls
takeaway-meeting-capture record --output DIR --capture-id ID
    [--scope discover | --scope system | --scope call --pid PID --bundle-id ID --platform P [--call-url URL]]
    [--microphone NAME_OR_UID] [--microphone-processing automatic|voice|voice-advanced-ducking|plain]
    [--accessibility on|off] [--seconds N]
```

`DIR` must exist, be private (0700) and empty. stdin takes `pause`, `resume` and `stop`; EOF and
SIGINT/SIGTERM also stop. `automatic` is the default microphone processing; the other modes are for
testing. Voice processing ducks every other app's audio, the call included: on built-in
speakers the call measured 8 dB quieter with `automatic` and `voice-advanced-ducking`, both at
Apple's lowest level (Minimum), and macOS has no public setting that turns ducking off. `plain`
records the raw microphone with no ducking, and the adapter cancels the call's echo with Takeaway's
echo canceller against the call track.

stdout is framed: `kind: u8`, `length: u32 LE`, `payload`. Kind `E` is one event line,
`event=<name> key=value ...`, with percent-encoded values. Kind `P` is PCM: `track: u8`
(0 microphone, 1 remote), `frame: u64 LE` on the shared 48 kHz timeline, then f32 LE samples.
`DIR/capture.journal` holds the event lines, synced per line, beside `microphone.caf` and
`remote.caf`.

| Event | Meaning |
| --- | --- |
| `prepared` | journal opened at frame 0 (`captureId`, `originHostSeconds`) |
| `started` | running; `scope` `application` or `system`, `pid`, `bundleId`, `platform`, `callUrl`, `microphoneName`, `micProcessing` |
| `microphone-configured`, `-interrupted`, `-recovered`, `-unavailable`, `-startup-retry` | microphone graph and device changes; `voiceProcessing` is provenance; `microphone-configured` names the default input the graph records (`microphoneId`, `microphoneName`), never the engine's aggregate; `microphone-interrupted` has a `reason`: `configuration-changed`, `input-changed`, `output-changed`, `audio-service-restarted` or `stalled` (no buffers arrived) |
| `microphone-voice-processing` | read back from the running voice processing unit: `duckingLevel` (0 default, 10 minimum, 20 medium, 30 maximum), `advancedDucking`, `agc`; `message` if unreadable |
| `call-audio-configured`, `-interrupted`, `-unavailable`, `-processes-changed` | process tap lifecycle |
| `*-buffer-dropped` | an unusable device buffer stayed silence |
| `tick frame` | live watermark, 0.5 s behind the host clock; advances through pauses (stdout only) |
| `paused frame`, `resumed frame`, `command-error` | acknowledgements of stdin commands |
| `meeting-observation`, `meeting-observation-unavailable` | every accepted read refreshes live roster evidence; the journal keeps changes only; stamped with the read's start `frame` |
| `stopping`, `ended` | `ended` has `reason`, `frames` (both tracks padded to it) and per-track frame counts and peaks |
| `live-output-overrun` | Takeaway stopped reading; the capture fails, its tracks are kept |
| `failed code message` | fatal; exit status 1. Codes include `microphone_not_default`, `microphone_permission`, `call_app_unavailable`, `staging_invalid`, `live_output_overrun` |

`calls` prints one `call` event per supported app (`bundleId`, `platform`, `status`, `callUrl`),
then `done`. `version` prints `protocol=1`.

## Licence

Licence record: [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md).
