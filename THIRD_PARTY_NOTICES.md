# Third-party notices

Takeaway is licensed under the AGPL-3.0-only (see [LICENSE](LICENSE)). It includes the
following machine-learning models, which keep their own licenses. All of them allow commercial use.

These files came from anarlog, which did not record their exact source. Each appears to be an
ONNX conversion of the upstream model named below; the names and sizes fit, but the files are not
byte-identical to any upstream release.

| Model | Files | Upstream | License |
| --- | --- | --- | --- |
| DTLN-aec echo cancellation | `crates/aec/data/models/model_{128,256,512}_{1,2}.onnx` | [breizhn/DTLN-aec](https://github.com/breizhn/DTLN-aec) `dtln_aec_*` models, converted from TensorFlow Lite to ONNX | MIT, Copyright (c) 2020 Nils L. Westhausen |
| Silero VAD voice activity detection | `crates/vad/data/models/silero_v6.2.onnx` | [snakers4/silero-vad](https://github.com/snakers4/silero-vad) | MIT, Copyright (c) 2020-present Silero Team |
| pyannote segmentation-3.0 speaker segmentation | `crates/pyannote-local/src/data/segmentation.onnx` | [pyannote/segmentation-3.0](https://huggingface.co/pyannote/segmentation-3.0), converted to ONNX | MIT, Copyright (c) 2023 CNRS |
| WeSpeaker ResNet34-LM speaker embedding | `crates/embedding/src/onnx/embedding.onnx` | [wespeaker-voxceleb-resnet34-LM](https://huggingface.co/pyannote/wespeaker-voxceleb-resnet34-LM) by the [WeSpeaker](https://github.com/wenet-e2e/wespeaker) project, converted to ONNX | [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) |

## Fonts

The Mac app bundles two typefaces under the SIL Open Font License 1.1, which allows
commercial use. Neither declares a Reserved Font Name. The files are static instances cut with
fontTools from the variable fonts in the [Google Fonts repository](https://github.com/google/fonts);
the full license text sits next to them.

| Font | Files | Upstream | License |
| --- | --- | --- | --- |
| Inter Tight, weights 300 to 700 and italics | `packages/design-system/fonts/InterTight*.ttf` | [rsms/inter-tight](https://github.com/rsms/inter-tight) | OFL 1.1, Copyright 2022 The Inter Project Authors, [InterTight-OFL.txt](packages/design-system/fonts/InterTight-OFL.txt) |
| Newsreader, weight 340 at the 32 optical size | `packages/design-system/fonts/Newsreader-340.ttf` | [productiontype/Newsreader](https://github.com/productiontype/Newsreader) | OFL 1.1, Copyright 2020 The Newsreader Project Authors, [Newsreader-OFL.txt](packages/design-system/fonts/Newsreader-OFL.txt) |

## Icons

The app's icons are SVGs from these sets. Brand marks are the trademarks of their owners.

| Set | Where | Upstream | License |
| --- | --- | --- | --- |
| Tabler Icons | `apps/desktop-gpui/src/**/*.svg` | [tabler/tabler-icons](https://github.com/tabler/tabler-icons) | MIT, Copyright (c) 2020-2024 Paweł Kuna |
| Hugeicons, free set | `apps/desktop-gpui/assets/*.svg`, `apps/desktop-gpui/src/**/*.svg` | [hugeicons/hugeicons-react](https://github.com/hugeicons/hugeicons-react) | MIT, Copyright (c) Hugeicons |
| Lucide | `apps/desktop-gpui/src/**/*.svg` | [lucide-icons/lucide](https://github.com/lucide-icons/lucide) | ISC, Copyright (c) Lucide Contributors 2022, with portions Copyright (c) Cole Bemis 2013-2022 under MIT |
| Lobe Icons, provider marks | `apps/desktop-gpui/src/product/**/*.svg` | [lobehub/lobe-icons](https://github.com/lobehub/lobe-icons) | MIT, Copyright (c) 2023 LobeHub |

## Other bundled code and fonts

| What | Where | License |
| --- | --- | --- |
| Pretendard typeface, used in PDF export | `crates/export-core/fonts/` | OFL 1.1, [OFL.txt](crates/export-core/fonts/OFL.txt) |
| mdast-util-to-markdown | `crates/tiptap/vendor/mdast_util_to_markdown/` | MIT, licence beside the code |

## Libraries

Every Rust crate and Swift package compiled into the Mac app and the CLI is listed in
[THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md), grouped by licence, with its copyright lines,
every NOTICE file word for word and the full text of each licence. The app bundles that file as
`THIRD-PARTY-LICENSES.txt`. `scripts/third-party-licenses.py` regenerates it from the lockfiles.
No npm package ships in the Mac app or the CLI; `apps/takeaway-api` runs only as a hosted service.

Most libraries are under MIT, Apache-2.0, BSD, ISC, Zlib or Unicode-3.0 terms. These need a
closer note:

| What | Where it comes in | Licence and what it asks |
| --- | --- | --- |
| LAME 3.100 MP3 encoder | `mp3lame-sys` 0.1.11, through `mp3lame-encoder` 0.2.3, used for MP3 export | LAME is under the GNU Library GPL version 2 or later. The Rust wrappers say LGPL-3.0. `mp3lame-sys` builds LAME from the source inside the crate and links it statically into the app. LAME copyright (c) 1999-2011 The LAME Project, (c) 1999-2001 Mark Taylor, (c) 1998 Michael Cheng, (c) 1995-1997 Michael Hipp (mpglib), and others named in its source; see [lame.sourceforge.io](https://lame.sourceforge.io/). Because the link is static, the LGPL asks that you can relink the app with a modified LAME. Takeaway's complete source, including the exact LAME source it builds from (the `mp3lame-sys` crate pinned in `Cargo.lock`), is public under the AGPL, so you can rebuild the app with your own LAME. |
| Symphonia audio decoders | `symphonia` 0.5.5 and its `symphonia-*` crates; also `option-ext` 0.2.0 | MPL-2.0. Takeaway does not modify these files. Their source is at [github.com/pdeljanov/Symphonia](https://github.com/pdeljanov/Symphonia) and on crates.io, and the MPL-2.0 text is in THIRD_PARTY_LICENSES.md. |
| Mozilla's root certificate list | `webpki-roots` and `webpki-root-certs` 1.0.7 | CDLA-Permissive-2.0, text in THIRD_PARTY_LICENSES.md. |
| PDF export fonts | `typst-assets` 0.14.2 with its `fonts` feature, used by `crates/export-core` | Embeds Libertinus Serif (OFL 1.1, Reserved Font Names "Linux Libertine", "Biolinum", "STIX Fonts"), New Computer Modern (GUST Font License), DejaVu Sans Mono (Bitstream Vera licence; DejaVu changes public domain), Foxit fonts from PDFium (BSD-style) and CC0 ICC profiles. The crate's NOTICE is reproduced in full in THIRD_PARTY_LICENSES.md. |
| Citation styles and locales | `hayagriva` 0.9.1 with its default `archive` feature | The bundled CSL styles and locales are under [CC BY-SA 3.0](https://creativecommons.org/licenses/by-sa/3.0/), by the Citation Style Language project and its contributors. Takeaway does not change them. |
| ONNX Runtime | `ort` / `ort-sys` 2.0.0-rc.10, which fetch a prebuilt static `libonnxruntime` at build time | MIT, Copyright (c) Microsoft Corporation. ONNX Runtime's own third-party notices come with its release, not with the crate, and are not yet reproduced here (see Unverified in THIRD_PARTY_LICENSES.md). |
| MLX | `mlx-swift` 0.31.4, through `soniqo/speech-swift` | MIT, Copyright (c) 2023 ml-explore. Bundles fmt, nlohmann/json and Apple's metal-cpp, whose licences are reproduced in THIRD_PARTY_LICENSES.md. |

## Models downloaded on request

The app does not ship these. It downloads them at run time from the sources below. Each keeps its
own licence.

| Model | Downloaded from | Licence and attribution |
| --- | --- | --- |
| Llama 3.2 3B Instruct, Q4_K_M GGUF, for on-device summaries | [lmstudio-community/Llama-3.2-3B-Instruct-GGUF](https://huggingface.co/lmstudio-community/Llama-3.2-3B-Instruct-GGUF), a quantised conversion of [meta-llama/Llama-3.2-3B-Instruct](https://huggingface.co/meta-llama/Llama-3.2-3B-Instruct) | Built with Llama. Llama 3.2 is licensed under the Llama 3.2 Community License, Copyright © Meta Platforms, Inc. All Rights Reserved. Use is subject to the [Llama 3.2 Community License](https://www.llama.com/llama3_2/license/) and the [Acceptable Use Policy](https://www.llama.com/llama3_2/use-policy/). |
| Parakeet TDT 0.6B v3, Core ML INT8 ("Parakeet Batch") | [aufklarer/Parakeet-TDT-v3-CoreML-INT8-30s](https://huggingface.co/aufklarer/Parakeet-TDT-v3-CoreML-INT8-30s), a third-party conversion of [nvidia/parakeet-tdt-0.6b-v3](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3) | Parakeet TDT 0.6B v3 by NVIDIA, licensed under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). Converted to Core ML and quantised to INT8 by a third party; Takeaway makes no further changes. The conversion repository's own licence is unverified. |
| Parakeet EOU 120M, Core ML INT8 ("Parakeet Streaming") | [aufklarer/Parakeet-EOU-120M-CoreML-INT8](https://huggingface.co/aufklarer/Parakeet-EOU-120M-CoreML-INT8), a third-party conversion of NVIDIA's Parakeet realtime EOU 120M model | Licensed by NVIDIA Corporation under the [NVIDIA Open Model License](https://www.nvidia.com/en-us/agreements/enterprise-software/nvidia-open-model-license/). The conversion repository's own licence is unverified. |
| Omnilingual ASR CTC 300M, Core ML INT8 | [aufklarer/Omnilingual-ASR-CTC-300M-CoreML-INT8-10s](https://huggingface.co/aufklarer/Omnilingual-ASR-CTC-300M-CoreML-INT8-10s), a third-party conversion of Meta's Omnilingual ASR | Believed Apache-2.0. Unverified. |
| Qwen3-ASR 0.6B (MLX 4-bit) and 1.7B (MLX 8-bit) | [aufklarer/Qwen3-ASR-0.6B-MLX-4bit](https://huggingface.co/aufklarer/Qwen3-ASR-0.6B-MLX-4bit) and [aufklarer/Qwen3-ASR-1.7B-MLX-8bit](https://huggingface.co/aufklarer/Qwen3-ASR-1.7B-MLX-8bit), third-party conversions of Alibaba's Qwen3-ASR | Believed Apache-2.0. Unverified. |
| Whisper, ggml q8_0 (tiny, base, small, their English-only versions, and large-v3-turbo) | [ggerganov/whisper.cpp](https://huggingface.co/ggerganov/whisper.cpp) | MIT. Whisper weights Copyright (c) 2022 OpenAI; ggml conversions by the whisper.cpp project, MIT. |

## Brand marks

Brand marks are the trademarks of their owners; no endorsement implied. The app shows them only to
name the service or app they stand for. These files were not drawn for Takeaway, and where they came
from was not recorded when they were added. The "likely source" column is what the files themselves
show.

| File | Shows | Likely source |
| --- | --- | --- |
| `apps/desktop-gpui/assets/product/brands/alebex-icon.svg` | Alebex | Drawn in this repository (a letter "A" on a tile); not a third-party file |
| `apps/desktop-gpui/assets/product/brands/apple-reminders.png` | Apple Reminders | Source not recorded (raster with Adobe XMP metadata) |
| `apps/desktop-gpui/assets/product/brands/aquavoice-black.png` | Aqua Voice | Source not recorded |
| `apps/desktop-gpui/assets/product/brands/cartesia-mark.svg` | Cartesia | Source not recorded |
| `apps/desktop-gpui/assets/product/brands/deepgram-mark.svg` | Deepgram | Likely [Simple Icons](https://simpleicons.org/) (CC0 1.0); its 24-pixel `role="img"` and `<title>` format |
| `apps/desktop-gpui/assets/product/brands/github-icon.svg` | GitHub | Source not recorded |
| `apps/desktop-gpui/assets/product/brands/gladia-mark.svg` | Gladia | Source not recorded |
| `apps/desktop-gpui/assets/product/brands/gradium-icon.svg` | Gradium | Source not recorded |
| `apps/desktop-gpui/assets/product/brands/inworld-icon.png` | Inworld | Source not recorded |
| `apps/desktop-gpui/assets/product/brands/model-icons/meta-logo.svg` | Meta | Likely Wikimedia Commons; the file says "Graphic created by Detmar Owen" |
| `apps/desktop-gpui/assets/product/brands/modulate-icon.png` | Modulate | Source not recorded |
| `apps/desktop-gpui/assets/product/brands/nari-icon.png` | Nari Labs | Source not recorded |
| `apps/desktop-gpui/assets/product/brands/pyannote-logo-black.png` | pyannote | Source not recorded |
| `apps/desktop-gpui/assets/product/brands/revai-mark.svg` | Rev AI | Source not recorded (an embedded raster in an SVG wrapper) |
| `apps/desktop-gpui/assets/product/brands/smallestai-mark.svg` | Smallest AI | Source not recorded (an embedded raster in an SVG wrapper) |
| `apps/desktop-gpui/assets/product/brands/soniox-black.png` | Soniox | Source not recorded |
| `apps/desktop-gpui/assets/product/brands/speechmatics-mark.svg` | Speechmatics | Source not recorded (an embedded raster in an SVG wrapper) |
| `apps/desktop-gpui/assets/product/brands/unsloth-mark.png` | Unsloth | Source not recorded |
| `apps/desktop-gpui/assets/product/brands/venice.png` | Venice | Source not recorded (exported from Figma) |
| `apps/desktop-gpui/assets/product/brands/wispr-flow-icon.png` | Wispr Flow | Source not recorded |
| `apps/desktop-gpui/packaging/resources/notification-icons/google-meet.svg` | Google Meet | Likely Wikimedia Commons; edited in Inkscape as `Google_Meet_icon_(2026).svg` |
| `apps/desktop-gpui/packaging/resources/notification-icons/webex.svg` | Webex | Likely brandlogos.net; the file's title says so |
| `apps/desktop-gpui/packaging/resources/notification-icons/microsoft-teams.svg`, `slack.svg`, `zoom.svg`, `x-calls.svg` | Microsoft Teams, Slack, Zoom, X | Source not recorded |
| `apps/desktop-gpui/packaging/resources/notification-icons/*.png` (Cal.com, Cal Video, Daily, Discord, GoToMeeting, Jitsi, KakaoTalk, LINE, Messenger, phone, Signal, Telegram, WhatsApp, Whereby) | Those apps | Source not recorded |
| `apps/desktop-gpui/src/editor/icons/{Airtable,Asana,Atlassian,Calendly,Dropbox,Loom,Miro,Trello,Zoom}Logo.svg` | Those services | Simplified redraws from basic shapes in brand colours; source not recorded |
| `apps/desktop-gpui/src/editor/icons/{Discord,Figma,Github,Google,Linear,Notion,Slack}Logo.svg` | Those services | Source not recorded |

## Test data

The test recordings and transcripts in `crates/data/src` and `crates/aec/data/inputs` come from
meeting IS1008a of the [AMI Meeting Corpus](https://groups.inf.ed.ac.uk/ami/corpus/) by the AMI
project, licensed under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). They were
trimmed, resampled, re-encoded and mixed with a synthetic echo, and some JSON fixtures were
synthesized from the AMI annotations; [licenses/provenance-data.md](licenses/provenance-data.md) lists
the changes. They are used only by tests and are not shipped in the app.

## MIT License

Applies to the DTLN-aec, Silero VAD and pyannote segmentation-3.0 models, with the copyright
notices listed above.

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## Ported code

Some code in this repository was ported from another project. These are the records of what was
ported, from where and on what terms. Each part also has a pointer file in [`licenses/`](licenses/).
Each file that was ported or translated starts with `SPDX-License-Identifier: GPL-3.0-or-later`
and a line saying it was modified for Takeaway in 2026, pointing here for its origin and copyright.

### Char meeting automation (chat notice, shared Accessibility helpers) (`crates/detect`)

| Field     | Value                                                                                                                         |
| --------- | ----------------------------------------------------------------------------------------------------------------------------- |
| Upstream  | Char (`fastrepl/char`), read from a frozen export, not a checkout                                                             |
| Revision  | `d4608723d8ac328ab91091803a08c4585a0dc244`, which contains the reviewed notices branch head `729e5ed21f6cad56292b7c5bcee64d571dfc777d` |
| License   | GNU General Public License v3.0 or later (upstream `LICENSE`)                                                                 |
| Copyright | "Char Copyright (C) 2023-present Fastrepl, Inc."                                                                              |
| How used  | Source copied and modified (Anarlog crate versions, names, and exact-process targeting); see Files                            |
| Status    | Used under GPL-3.0-or-later (text in `LICENSE-GPL-3.0`). GPL-3.0 section 13 allows combining it with the rest of Takeaway under AGPL-3.0-only. This code stays under GPL-3.0-or-later and is not covered by Jino Labs' commercial terms. |

#### Files

| Anarlog path                                     | Upstream path (`crates/desktop-agent-automation/src/`)                     | Changes                                                                                                                      |
| ------------------------------------------------ | -------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------- |
| `src/meeting_automation/mod.rs`                  | `meeting_chat/mod.rs` (`MeetingApp`)                                       | Renamed `NativeMeetingApp`; adds `from_bundle_id`, `as_str`                                                                  |
| `src/meeting_automation/matching.rs`             | `meeting_chat/matching.rs` (call window and markers)                       | Split out so the camera switch shares it                                                                                     |
| `src/meeting_automation/macos/applications.rs`   | `common/macos/applications.rs`                                             | `lock_meeting_app`; `bundle_id_of` moved here; no enumeration of running copies; uses `overlay-kit`                      |
| `src/meeting_automation/macos/ax.rs`             | `common/macos/ax.rs`                                                       | Attribute names inlined (no `hypr-ax`); unused geometry helpers dropped                                                      |
| `src/meeting_chat/mod.rs`                        | `meeting_chat/mod.rs`                                                      | Requires the confirmed pid (no scan of every running copy); `validate_notice`; `may_have_sent`                               |
| `src/meeting_chat/matching.rs`                   | `meeting_chat/matching.rs` (chat input, open-chat control, draft)          | Unchanged rules and fixtures                                                                                                 |
| `src/meeting_chat/send.rs`                       | `meeting_chat/send.rs`                                                     | `is_focused_at_front` split into `can_type`/`can_send`; adds a test that a cancel after Return cannot make it `Cancelled`     |
| `src/meeting_chat/macos.rs`                      | `meeting_chat/macos.rs`                                                    | Exact pid only, re-checks the pid's bundle under the lock; uses `overlay-kit` input, pasteboard and main-thread helpers |

The durable claim, cancellation registry and dispatch rules in `crates/detect/src/meeting_notice` and `crates/db-app/src/meeting_notice_ops.rs` follow the behavior of Char's `char/apps/desktop/src/main/reactions/meeting-chat-notice.ts`, `native-meeting/chat-notice-ledger.ts`, `native-meeting/chat-notice-host.ts` and `crates/desktop-napi/src/meeting_chat.rs`. They are rewritten in Rust for Anarlog's SQLite store and lifecycle, not copied.

### Meeting audio timeline (`crates/audio`)

`CaptureTimeline::append` and `CaptureTimeline::capture_ms` in `src/meeting.rs` are Rust adaptations of Char's `AudioTimeline.append` and `AudioTimeline.milliseconds`. The port retains Char's rules for merging adjacent spans, rejecting backwards audio, handling timestamps within one millisecond of the last frame, and mapping a word's start and end across a pause. The Rust implementation returns fractional milliseconds.

The upstream repository is `fastrepl/char` at `d4608723d8ac328ab91091803a08c4585a0dc244`. Char's copyright notice names Fastrepl, Inc. (2023–present) and specifies GPL-3.0-or-later. [Upstream source](https://github.com/fastrepl/char/blob/d4608723d8ac328ab91091803a08c4585a0dc244/char/apps/desktop/src/main/native-meeting/audio-timeline.ts) · [Upstream license](https://github.com/fastrepl/char/blob/d4608723d8ac328ab91091803a08c4585a0dc244/LICENSE)

Used under GPL-3.0-or-later (text in `LICENSE-GPL-3.0`). GPL-3.0 section 13 allows combining it with the rest of Takeaway under AGPL-3.0-only. This code stays under GPL-3.0-or-later and is not covered by Jino Labs' commercial terms.

### Provenance: browser Meet bridge (`crates/transcription-core/src/browser_meeting`)

Upstream: Char, Fastrepl, Inc. Frozen export of commit `d4608723d8ac328ab91091803a08c4585a0dc244`, which contains the reviewed Meet attachment head `12bf21bcbd3ceb763a9f3495b803135574037ec0`. The export's `LICENSE` is GPL-3.0-or-later. Used under GPL-3.0-or-later (text in `LICENSE-GPL-3.0`). GPL-3.0 section 13 allows combining it with the rest of Takeaway under AGPL-3.0-only. This code stays under GPL-3.0-or-later and is not covered by Jino Labs' commercial terms.

| Anarlog file | Char source | Use |
| --- | --- | --- |
| `route.rs` | `char/apps/desktop/src/main/online/browser-meeting.ts` | Translated to Rust and modified. Kept: holds, link staleness and takeover, owner-aware detach, the follow checks (confirmed call, browser family, exact canonical URL), notice/camera handout deduplication, outcome acceptance, and refusal wording. Link tokens now come from the shared meeting runtime. Starts go through the app's recorder port. The follow checks also apply to takeovers. A claim nobody received is released. |
| `relay.rs` | `char/apps/cli/src/next/browser-meeting.ts` | Translated and modified. Kept: one-change-at-a-time reporting, first-`started` handout, polling, and close/leave semantics. It runs in the app per socket connection rather than in the CLI. Cues go to the route as they arrive, and refused commands keep the link. |
| `call.rs` | `meetCallOf`, `browserOf` and `BROWSERS` in `browser-meeting.ts` | Translated, with the same accepted and refused forms. |
| `outcome.rs` | `CHAT_OUTCOMES`, `CHAT_UNSENT` and `CAMERA_UNTOUCHED` in `browser-meeting.ts`; outcome names from `char/browser-save-extension/next/meeting-chat.js` and `meeting-camera.js` | Translated. Mapped onto the shared four notice results. |
| `cues.rs` | Event shapes from `char/browser-save-extension/next/meeting-speakers.js` | Reference only. The reader is new. |
| `protocol.rs`, `port.rs`, `transport.rs` | None | New for Anarlog: the socket, hello, endpoint record, and port replace Char's loopback HTTP route and CLI. |
| `tests.rs` | `char/apps/desktop/src/main/online/browser-meeting.test.ts` | The scenarios were re-expressed against Anarlog's port and runtime rules. |

### Meeting capture (`tools/meeting-capture`)

Ported from Char (Fastrepl, Inc.) commit `d4608723d8ac328ab91091803a08c4585a0dc244`,
`tools/meeting-capture-lab`:

- Copied with renames only: `Sources/AudioEngineGuard`, `Sources/MeetingAccessibility`,
  `CaptureCore/{AudioTrack,CallAudio,OutputRoute,Timeline,VoiceMicrophone,MeetingObservation}.swift`,
  and their tests under `Tests/`.
- Modified: `CaptureCore/NativeCapture.swift` (Takeaway-owned staging, line-protocol journal, live
  output, watermark, coded refusals, no permission prompt) and `CaptureCLI/main.swift` (rewritten
  for this protocol). New: `CaptureCore/Wire.swift` and `LiveOutputTests.swift`.
- Not ported: Char's speech, diarization (FluidAudio), playback mixdown, and manual speaker cues.

Char's upstream source is distributed under GPL-3.0-or-later. Used under GPL-3.0-or-later (text in `LICENSE-GPL-3.0`). GPL-3.0 section 13 allows combining it with the rest of Takeaway under AGPL-3.0-only. This code stays under GPL-3.0-or-later and is not covered by Jino Labs' commercial terms.

### Meeting speaker naming (`crates/transcript/src/meeting_speakers.rs`)

Provenance (third-party): behavior and thresholds follow Char (github.com/fastrepl/char at d4608723d8ac328ab91091803a08c4585a0dc244, `char/apps/desktop/src/main/native-meeting/speaker-naming.ts` and `meeting-speakers.ts`; Fastrepl, Inc.; GPL-3.0), used only as a behavioral reference. This module was written for Takeaway's word and identity model; no Char source was copied.
