# Video: having a video watched

Status: **built 2026-12-06, never run against TwelveLabs.** No key was at hand: the service's part is written from
its documentation and tested against local servers that play it (§7). The download from YouTube ran for real.

## 1. What it is

The tutor and the researcher can send a video to a video model and ask one question about what it shows. The model
is TwelveLabs' Pegasus, which reads picture and sound together. The answer comes back as text.

Why it exists: a video's captions hold only what is said (`docs/learning-system.md` §15). Where a video teaches
through its picture (a demonstration, a technique done by hand, what is drawn on a board and never read out), an
agent that reads captions can't tell what the video shows, and so can't check that a video it recommends shows what
it claims.

What it is not:
- **A replacement for captions.** What is said is in the captions, exact and free. Watching costs the learner's
  TwelveLabs minutes, a download and several minutes of waiting, so it is for the picture only (§4).
- **A source to quote.** The answer is a model's description. The tool's result says so, and both prompts tell the
  agent to report it as what a model saw.
- **For every agent.** Only the researcher and the tutor (while it measures and teaches) get the tool. The planner,
  the coach and the graph builder don't.

Off is the default: the tool exists only while a TwelveLabs key is set in Settings → Learning → Video.

## 2. Path of one watch

```
video_watch { url, question, visualNeed, from?, to? }
  crates/harness/video.rs      the call is checked; the learner's rules; the ledger of what was sent
  crates/harness/youtube.rs    a YouTube link: the video's one whole file (360p) and its download
  crates/harness/web.rs        any download goes through the guard (no address on this device or its network)
  crates/providers/video.rs    TwelveLabs: upload, wait, ask, wait
```

1. **The link** is a YouTube video (`watch?v=`, `youtu.be/`, `shorts/`…) or a direct link to a video file. A
   playlist, and a page that plays a video, are refused: other video sites are not read.
2. **A video sent before is not sent again.** `<config>/video/assets.json` (device-local, not synced) maps a video
   to its asset in the learner's TwelveLabs account. The asset is checked to still be there; if it is, the question
   goes straight to step 5.
3. **The rules** (§4) are applied with what is known before anything is fetched: the day's count, and for YouTube
   the length and the size the player states.
4. **Download and upload.** The file goes into `<config>/video/` and is deleted as soon as it is uploaded, or the
   attempt ends. One video is fetched and uploaded at a time.
   - **YouTube.** The player (asked as the Android app asks, as for captions) lists one file with picture and sound
     together, at 360p; sharper pictures exist only as separate picture and sound streams, which would need a muxer
     and are not used. 360 lines is also the least TwelveLabs accepts. The file's size is read with a one-byte
     range request, and the file is then fetched in 10 MB pieces (`&range=a-b` in the link): YouTube slows one long
     request until it stops. A piece that breaks off is continued from the byte it reached; four requests in a row
     that bring nothing end the download with the reason.
   - **A direct link** is fetched as it is. Its server must call it a video (`video/*`), or name a video file
     ending without saying a type.
5. **The question.** The model is asked about the whole video, or the part from `from` to `to` (seconds, or `4:10`
   as the captions tag time; a YouTube link's own `t=` is the start when `from` is absent). The prompt is the
   question, what the caller needs from the picture, and an instruction to give times and to say when the video
   doesn't show what is asked.
6. **The result** names the video, the part watched, the model and the question, then the answer, then the caution
   that a model watched it.

**Two callers.** The researcher waits for the result inside its run, at most two videos a run. The tutor's call is
answered at once and runs as a background job of kind `video`, like a research request: its notes arrive as a
`[video notes]` message (tag `video-notes`) and wake the tutor. A job interrupted by closing the app starts again
at the next start, and finds its upload in the ledger if it got that far.

## 3. The service

TwelveLabs' API v1.3, read on 2026-12-06 (§8). Base `https://api.twelvelabs.io/v1.3`, key in `x-api-key`.

| Step | Request | Then |
|---|---|---|
| Upload | `POST /assets`, multipart: `method=direct`, `file`, `enable_hls=false`, `enable_thumbnail=false` | `GET /assets/{id}` every 3 s until `status` is `ready` (its `duration` is the video's length) or `failed` (its `error`); 20 minutes at most |
| Ask | `POST /analyze/tasks`: `model_name: "pegasus1.6"`, `video: { type: "asset_id", asset_id }`, `prompt`, `start_time?`, `end_time?` | `GET /analyze/tasks/{id}` every 3 s until `ready` (`result.data`, and `finish_reason: "length"` when the answer was cut), `failed` or `canceled`; 40 minutes at most |
| Check | `GET /assets/{id}` | 404 or `failed`: the video is uploaded again |
| Remove | `DELETE /assets/{id}` | used only for a direct link that turns out longer than the rules allow |

- **TwelveLabs is in the provider list as video-only**, as Deepgram and Groq are speech-only: `ProviderSpec.wire` is
  `None`, the model pickers and Settings → Models → Providers leave it out, and its key is set in the Video section.
  The key is kept where every key is (`secrets.rs`); `TWELVELABS_API_KEY` in the environment works too.
- **The asynchronous route is used for every video.** It takes videos of two hours where the synchronous one takes
  one, and no request stays open while the model works.
- **One upload request, so 200 MB at most.** Larger files need TwelveLabs' multipart upload, which is not built. A
  360p file from YouTube is about 1.8 to 2.2 MB a minute, so an hour is about 110 to 130 MB.
- **What TwelveLabs requires of a video** (its documentation): 360×360 to 5184×2160, an aspect ratio between 1:2.4
  and 2.4:1, any format FFmpeg reads. A video it refuses fails at the upload with its reason.
- **An upload stays in the learner's account.** That is what makes a second question cheap. Nothing here deletes it,
  and the Video section says so.

## 4. Only when the picture is needed

The learner asked for this to be explicit, and it is said in three places and checked in one.

- **The tool's description** says it is only for what the picture holds and the captions don't, and that each call
  downloads the video, spends the learner's minutes and takes minutes.
- **Both prompts** (`tutor/base.md` "Having a video watched, rarely", `jobs/researcher.md` "Having a video watched",
  each behind the `video` flag) say: read the captions first; never have a video watched for something they answer;
  name the part; ask one specific question.
- **`visualNeed` is a required argument**: what the question needs from the picture and why the captions don't give
  it. A call without it, or with fewer than three words in it, is refused before anything is fetched, and the
  refusal points to the captions. It is sent to the video model with the question.

What code can't check is whether the stated need is true. A model can write a plausible `visualNeed` for a question
the captions answer. The learner's rules are the bound on what that costs.

**The rules** (Settings → Learning → Video; `settings.json` `video`):

| Rule | Default | Range | Applied |
|---|---|---|---|
| Largest video (MB) | 200 | 1–200 | Before the download when the size is stated (YouTube's bit rate times length, a server's `Content-Length`, the range request's answer); otherwise the download stops when it passes the limit |
| Longest video (minutes) | 60 | 1–120 | Before the download for YouTube. A direct link's length is known only after the upload: an over-long one is deleted from the account and not asked about |
| New videos a day | 5 | 1–50 | Before the download. Counts videos uploaded from this device since midnight UTC; a question about a video already uploaded doesn't count |

The upper ends are the service's: one upload of 200 MB, a video of two hours.

## 5. Commands, settings and tools

| | |
|---|---|
| `video_watch { url, question, visualNeed, from?, to? }` | researcher: the notes, or `video_watch failed: <reason>`. Tutor (measure, teach): an acknowledgement; the notes arrive as a `[video notes]` message. Offered only while a key is set |
| `set_video_rules({ rules })` | `{ maxMb, maxMinutes, perDay }`, brought inside the ranges; returns them as saved |
| `get_settings().video` | the rules; the defaults when never set |
| `list_providers()` | each entry gains `video`; the TwelveLabs entry has `chat: false`, `speech: null`, `video: true` |
| `save_api_key` / `remove_credential` with `provider: "twelvelabs"` | the key, as for any provider |
| job `kind: "video"` | `question` is the tutor's question; `result: { notes }` or an error |

## 6. Limits

- **YouTube and direct links only.** No other video site. A video YouTube serves only as separate picture and sound
  streams can't be sent.
- **360p from YouTube.** Small writing on a board or a slide may not be readable at that size. Not measured.
- **A long video takes long, and YouTube sets the pace.** The download alone, measured on one day from one address
  that had already fetched a good deal (§7): 0.15 to 0.9 MB/s, so between two and fifteen minutes for an hour of
  video. Then the upload at the learner's uplink speed, TwelveLabs' processing, and the analysis.
- **200 MB and two hours**, from the service. The default length rule is one hour.
- **The download uses the same undocumented YouTube interface as the captions** (`youtube.rs`), and downloading is
  the part of it most likely to be closed. YouTube's terms of service don't allow downloading videos this way; the
  app does it only on an agent's explicit call, for a video the learner's rules admit, and keeps no copy.
- **Phones.** Nothing here needs a desktop, and nothing has run on a phone.

## 7. Verification, and what is missing

- `crates/providers/tests/video.rs`, against a local HTTP server: the upload form, the wait for `ready`, the
  analysis request and its wait, a cut answer, a failed upload and a failed task with the service's reasons, an asset
  that is gone, a refused key (401) and a spent plan (422).
- `crates/harness/src/video.rs` tests, against a local stand-in for YouTube and TwelveLabs: a whole watch and the
  notes it returns; a second question that fetches and sends nothing; each rule stopping a video before it is sent;
  calls without a real `visualNeed`, playlists, pages and local addresses refused; the download deleted.
- `crates/harness/src/youtube.rs`: a file fetched in pieces from a server that honours ranges, and refused by size.
- `crates/harness/tests/video_e2e.rs`, through the runtime with a scripted model: the tool and its prompt are
  absent without a key; the tutor's call runs as a job whose notes arrive as a tagged message and wake it; the
  researcher's third video in a run is refused.
- `crates/harness/src/prompts.rs`: with the `video` flag only the tutor's and the researcher's prompts name the tool.
- The UI check's `video` case (headless Chromium, mocked core): the section's states, the key, the rules, and the
  job line in each state with its notes.
- **Against YouTube itself** (2026-12-06, the development machine), the download only:
  - a 2:45 video (4.8 MB) arrived whole in 13 s, an MP4 within 3 KB of the size worked out from the player's bit
    rate, and a 1 MB limit refused it before any of it was fetched;
  - a 17-minute video (25 MB) arrived in pieces in 153 s, and in 97 s with the code as it now is: an MP4 of exactly
    the size YouTube stated. Before broken pieces were continued, the same download had ended at 8 MB with a
    dropped connection, and the same file asked for in one request stopped at 3 MB;
  - a 40-minute lecture (85 MB) reached 30 MB in six minutes and then stood still for four more, with the 20 s limit
    on each piece of a body never firing: a request for the next piece was waiting for an answer **[inference]**.
    The wait for a response's headers has had its own 20 s limit since. The lecture was not tried again to the end.

Missing:
- **TwelveLabs has never been called.** Every field name, status and limit above is from its documentation. The
  first real run may show a detail the documentation doesn't: the shape of a failed asset's `error`, how long
  processing takes, what a 360p lecture yields.
- **No model has used the tool**, so whether the "only for the picture" rule holds in practice is unknown.
- **Nothing measures the answers.** Whether Pegasus reads a board at 360p, or times events well enough to cite, is
  untested.
- **No video over 25 MB has been downloaded whole**, so how often a long download fails after its retries is
  unknown.

## 8. Sources

Read 2026-12-06:
- Create an asset (upload limits, statuses): https://docs.twelvelabs.io/v1.3/api-reference/upload-files/direct-uploads/create
- Retrieve an asset: https://docs.twelvelabs.io/v1.3/api-reference/manage-assets/retrieve
- Create an async analysis task: https://docs.twelvelabs.io/v1.3/api-reference/analyze-videos/create-async-analysis-task
- Retrieve analysis task status and results: https://docs.twelvelabs.io/v1.3/api-reference/analyze-videos/retrieve-analysis-task-status-results
- Sync analysis (the one-hour limit that route has): https://docs.twelvelabs.io/v1.3/api-reference/analyze-videos/analyze
- Pegasus 1.6 (video requirements, languages): https://docs.twelvelabs.io/v1.3/docs/concepts/models/pegasus/pegasus-1-6
