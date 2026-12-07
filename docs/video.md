# Video: having a video watched

Status: **built 2026-12-06, never run against TwelveLabs.** No key was at hand: the service's part is written from
its documentation and tested against local servers that play it (§7). The download from YouTube ran for real.

## 1. What it is

The agents that work out what is to be learned can send a video to a video model and ask one question about what it
shows: the tutor while it measures, the planner and the researcher. The model is TwelveLabs' Pegasus, which reads
picture and sound together. The answer comes back as text.

Why it exists: a video's captions hold only what is said (`docs/learning-system.md` §15). Where a video teaches
through its picture (a demonstration, a technique done by hand, what is drawn on a board and never read out), an
agent that reads captions can't tell what the video shows, and so can't check that a video it recommends shows what
it claims.

What it is not:
- **A replacement for captions.** What is said is in the captions, exact and free. Watching costs the learner's
  TwelveLabs minutes, a download and several minutes of waiting, so it is for the picture only (§4).
- **A source to quote.** The answer is a model's description. The tool's result says so, and each prompt tells the
  agent to report it as what a model saw.
- **For every agent, or for teaching.** The tool is for understanding the topic and its material before and while
  the plan is made (the learner's choice, 2026-12-07). The tutor has it in the measure phase only; once teaching
  starts it has none, and neither do the coach and the graph builder. A tutor that needs a video's picture while
  teaching asks for research (`research_request`), and the researcher may have the video watched: `tutor/base.md`
  says so in every phase while a key is set (§4).

Off is the default: the tool exists only while a TwelveLabs key is set in Settings → Learning → Video.

## 2. Path of one watch

```
video_watch { url, question, visualNeed, from?, to? }
  crates/harness/video.rs      the call is checked; the learner's rules; the ledger of what was sent
  crates/harness/ytdlp.rs      a YouTube link, with yt-dlp installed: up to 720p, picture and sound joined by ffmpeg
  crates/harness/youtube.rs    a YouTube link otherwise, or when yt-dlp fails: the video's one whole file (360p)
  crates/harness/web.rs        any download goes through the guard (no address on this device or its network)
  crates/providers/video.rs    TwelveLabs: upload, wait, ask, wait
```

1. **The link** is a YouTube video (`watch?v=`, `youtu.be/`, `shorts/`…) or a direct link to a video file. A
   playlist, and a page that plays a video, are refused: other video sites are not read.
2. **A video sent before is not sent again.** `<config>/video/assets.json` (device-local, not synced) maps a video
   to its asset in the learner's TwelveLabs account. The asset is checked to still be there; if it is, the question
   goes straight to step 5.
3. **The rules** (§4) are applied with what is known before anything is fetched: the day's count, and for YouTube
   the length and the size yt-dlp or the player states.
4. **Download and upload.** The file goes into `<config>/video/` and is deleted as soon as it is uploaded, or the
   attempt ends. One video is fetched and uploaded at a time.
   - **YouTube, through yt-dlp** when `yt-dlp` is on `PATH` (`ytdlp.rs`). YouTube keeps one file with picture and
     sound together, at 360p; every sharper picture is a picture stream and a sound stream apart. yt-dlp answers
     the checks YouTube puts before those streams by running YouTube's own player script, for which it needs a
     JavaScript runtime, and `ffmpeg` joins the two. Three programs are looked for:

     | Program | Without it |
     |---|---|
     | `yt-dlp` | the app's own downloader is used (below) |
     | `ffmpeg` | nothing can be joined, so yt-dlp fetches the 360p file |
     | `qjs` (QuickJS-NG), passed as `--js-runtimes quickjs:<path>` | yt-dlp uses Deno when that is installed; with neither it sees fewer of YouTube's files or none (§7) |

     Two runs per video. The first (`--skip-download --write-info-json`) writes the title, the length and the
     files on offer. The app chooses among them: the sharpest picture up to 720p whose size with its sound, plus 3%
     for joining, fits the learner's size rule; H.264 before another codec at the same height; the sound in the
     video's own language, as AAC near 128 kbit/s. When no pair fits, the 360p file with both. The second run
     (`--load-info-json -f <choice> --merge-output-format mp4`) downloads that from the first run's answer, so
     YouTube is asked once. 720p is the ceiling because a sharper picture multiplies the size against a 200 MB
     upload; whether the model reads more from 1080p is unmeasured.
   - **YouTube, by the app itself** when yt-dlp is not installed, and after yt-dlp fails for a reason that is not
     one of the learner's rules (the reason is logged; if this fails too, the error names both). The player
     (asked as the Android app asks, as for captions) lists the 360p file. Its size is read with a one-byte range
     request, and the file is then fetched in 10 MB pieces (`&range=a-b` in the link): YouTube slows one long
     request until it stops. A piece that breaks off is continued from the byte it reached; four requests in a row
     that bring nothing end the download with the reason.
   - **yt-dlp is given only a link the app built from the video's id**, never a link a model wrote: it follows
     links itself and has no guard against addresses on this device or its network. A direct link never goes to it.
     It runs with the app's `PATH` and proxy settings and nothing else of the app's environment (no keys), with
     `--ignore-config`, and keeps YouTube's player script between videos in `<config>/video/yt-dlp-cache/`.
   - **A direct link** is fetched as it is. Its server must call it a video (`video/*`), or name a video file
     ending without saying a type.
5. **The question.** The model is asked about the whole video, or the part from `from` to `to` (seconds, or `4:10`
   as the captions tag time; a YouTube link's own `t=` is the start when `from` is absent). The prompt is the
   question, what the caller needs from the picture, and an instruction to give times and to say when the video
   doesn't show what is asked.
6. **The result** names the video, the part watched, the model and the question, then the answer, then the caution
   that a model watched it.

**Three callers.** The researcher and the planner wait for the result inside their run, at most two videos a run
each. The planner's run shows the learner "Planner — drafting" for as long as that takes. The tutor's call (measure
phase) is answered at once and runs as a background job of kind `video`, like a research request: its notes arrive
as a `[video notes]` message (tag `video-notes`) and wake the tutor, in whatever phase the session is by then. A job
interrupted by closing the app starts again at the next start, and finds its upload in the ledger if it got that
far.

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
  360p file from YouTube is about 1.8 to 2.2 MB a minute, so an hour is about 110 to 130 MB. By the sizes YouTube
  stated for two lectures (§7), an animation at 720p is 1.5 MB a minute and a blackboard filmed at 480p is 3 MB a
  minute, so under the default rules a filmed lecture of an hour does not always fit at its sharpest and is sent
  at the next size down.
- **What TwelveLabs requires of a video** (its documentation): 360×360 to 5184×2160, an aspect ratio between 1:2.4
  and 2.4:1, any format FFmpeg reads. A video it refuses fails at the upload with its reason.
- **An upload stays in the learner's account.** That is what makes a second question cheap. Nothing here deletes it,
  and the Video section says so.

## 4. Only when the picture is needed

The learner asked for this to be explicit, and it is said in three places and checked in one.

- **The tool's description** says it is only for what the picture holds and the captions don't, and that each call
  downloads the video, spends the learner's minutes and takes minutes.
- **Three prompts** (`tutor/phases/measure.md` "Having a video watched", `planner/base.md` "A video's
  picture", `jobs/researcher.md` "Having a video watched", each behind the `video` flag) say: read the captions
  first; never have a video watched for something they answer; name the part; ask one specific question.
- **A goal learned mostly by watching is where the picture is needed** (the learner's choice, 2026-12-07, after a
  tutor told them the researcher only reads captions): a technique done by hand, drawing, an instrument, a sport,
  a program's interface. There the tutor's and the researcher's prompts call a watch the expected step. The
  researcher chooses its two videos of the run from their captions, has the part it would list watched and writes
  the venue's `note` from what the video model saw. `tutor/base.md` tells the tutor in every phase, teaching
  included, that finding and judging videos is the researcher's work, that the researcher can judge the picture
  (this sentence only while a key is set), and to name the learner's creators in the request, since the
  researcher never sees the conversation. The measure prompt adds that before the goal is set they go into
  `materials`.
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
| `video_watch { url, question, visualNeed, from?, to? }` | researcher: the notes, or `video_watch failed: <reason>`. Planner: the notes, or `video_watch refused: <reason>`. Tutor (measure only): an acknowledgement; the notes arrive as a `[video notes]` message. Offered only while a key is set |
| `set_video_rules({ rules })` | `{ maxMb, maxMinutes, perDay }`, brought inside the ranges; returns them as saved |
| `video_downloader()` | `{ ytdlp, ffmpeg, js, maxHeight }`: yt-dlp's version (it is run with `--version`) or `null`, whether `ffmpeg` and `qjs` are on `PATH`, and the sharpest picture a YouTube video is downloaded at here (720 or 360) |
| `get_settings().video` | the rules; the defaults when never set |
| `list_providers()` | each entry gains `video`; the TwelveLabs entry has `chat: false`, `speech: null`, `video: true` |
| `save_api_key` / `remove_credential` with `provider: "twelvelabs"` | the key, as for any provider |
| job `kind: "video"` | `question` is the tutor's question; `result: { notes }` or an error |

## 6. Limits

- **YouTube and direct links only.** No other video site, though yt-dlp reads many: a link a model wrote is never
  given to it (§2).
- **720p at most from YouTube, and 360p without yt-dlp and ffmpeg.** Small writing on a board or a slide may not be
  readable at 360p. Not measured at either size. A picture YouTube enlarged by machine (`-sr`, "AI-upscaled") is
  never taken: an old lecture filmed at 480p is sent at 480p.
- **yt-dlp has to be installed and kept current.** The app does not ship it, except in the Nix package, whose
  wrapper puts `yt-dlp`, `ffmpeg` and `qjs` after the learner's own `PATH`. Elsewhere the learner installs them,
  and Settings → Video says which were found. YouTube changes what yt-dlp must answer; a yt-dlp months old stops
  working, and Settings says when the one found is more than 90 days old. There is none on a phone.
- **A long video takes long, and YouTube sets the pace.** The download alone, measured on one day from one address
  that had already fetched a good deal (§7): 0.3 to 1.5 MB/s through yt-dlp and 0.15 to 0.9 MB/s by the app
  itself, so between one and fifteen minutes for an hour of video. Then the upload at the learner's uplink speed,
  TwelveLabs' processing, and the analysis.
- **200 MB and two hours**, from the service. The default length rule is one hour.
- **Both downloaders use interfaces YouTube does not document**, and downloading is the part most likely to be
  closed. YouTube's terms of service don't allow downloading videos this way; the app does it only on an agent's
  explicit call, for a video the learner's rules admit, and keeps no copy.
- **Phones.** Nothing here needs a desktop, and nothing has run on a phone.

## 7. Verification, and what is missing

- `crates/providers/tests/video.rs`, against a local HTTP server: the upload form, the wait for `ready`, the
  analysis request and its wait, a cut answer, a failed upload and a failed task with the service's reasons, an asset
  that is gone, a refused key (401) and a spent plan (422).
- `crates/harness/src/video.rs` tests, against a local stand-in for YouTube and TwelveLabs: a whole watch and the
  notes it returns; a second question that fetches and sends nothing; each rule stopping a video before it is sent;
  calls without a real `visualNeed`, playlists, pages and local addresses refused; the download deleted. With a
  shell script standing in for yt-dlp (Unix only): the length and size rules applied to what it reports before any
  download, the 720p pair uploaded and named in the notes, only the link built from the id handed over, its folder
  removed; and when it fails, the app's own download used, or both reasons returned.
- `crates/harness/src/ytdlp.rs`: the choice among the files yt-dlp lists, at five size limits and without ffmpeg; a
  live stream, a video with nothing between 360p and 720p, and an enlarged picture passed over.
- `crates/harness/src/youtube.rs`: a file fetched in pieces from a server that honours ranges, and refused by size.
- `crates/harness/tests/video_e2e.rs`, through the runtime with a scripted model: the tool and its prompt are
  absent without a key; the tutor's call runs as a job whose notes arrive as a tagged message and wake it; the
  researcher's and the planner's third video in a run is refused; once the plan is approved the teaching tutor has
  neither the tool nor its prompt.
- `crates/harness/src/prompts.rs`: with the `video` flag only the measure phase's, the planner's and the
  researcher's prompts name the tool.
- The UI check's `video` case (headless Chromium, mocked core): the section's states, the key, the rules, the
  downloader line with nothing installed, with all three programs and with an old yt-dlp alone, and the job line in
  each state with its notes.
- **Against YouTube itself** (2026-12-06, the development machine), the download only.

  Through yt-dlp 2026.08.19 with QuickJS-NG 0.17.0 and ffmpeg 9.0.1 (the Nix packages):

  | Video | Asked | Chosen | Got |
  |---|---|---|---|
  | 17 min, an animation | 3 s and 11 s | 720p H.264 with AAC (`136+140-6`) | 25.8 MB in 30 s, and again in 17 s; 1.8% over the sum of the two sizes YouTube stated |
  | 40 min, a blackboard lecture, 200 MB allowed | 3 s | the 720p picture YouTube enlarged from 480p (`398-sr+140`) | 181 MB in 613 s (0.3 MB/s), whole; 0.5% over the stated sum. This is what showed that enlarged pictures are listed, and they have been passed over since: the same lecture would now be sent at 480p, about 119 MB by the sizes stated |
  | the same, 60 MB allowed | 3 s | nothing: "the video is 80 MB, over the 60 MB limit" (its 360p file) | no download |

  With no JavaScript runtime at all, the same yt-dlp still listed the first video's files and warned that some may
  be missing. The pipeline's own test of this path uses a stand-in program; the three programs have run only from
  the module's functions (`ytdlp::probe`, `choose`, `fetch`), not from a `video_watch` call.

  By the app itself (360p):
  - a 2:45 video (4.8 MB) arrived whole in 13 s, an MP4 within 3 KB of the size worked out from the player's bit
    rate, and a 1 MB limit refused it before any of it was fetched;
  - the 17-minute video (25 MB) arrived in pieces in 153 s, 97 s and 157 s on three tries with the code as it now
    is: an MP4 of exactly the size YouTube stated. Before broken pieces were continued, the same download had ended
    at 8 MB with a dropped connection, and the same file asked for in one request stopped at 3 MB;
  - a 40-minute lecture (85 MB) reached 30 MB in six minutes and then stood still for four more, with the 20 s limit
    on each piece of a body never firing: a request for the next piece was waiting for an answer **[inference]**.
    The wait for a response's headers has had its own 20 s limit since. The lecture was not tried again to the end
    this way.

Missing:
- **TwelveLabs has never been called.** Every field name, status and limit above is from its documentation. The
  first real run may show a detail the documentation doesn't: the shape of a failed asset's `error`, how long
  processing takes, what a 360p lecture yields.
- **No model has used the tool**, so whether the "only for the picture" rule holds in practice is unknown.
- **Nothing measures the answers.** Whether Pegasus reads a board at 360p or at 720p, or times events well enough
  to cite, is untested, and so is whether it takes every file yt-dlp and ffmpeg produce (an MP4 holding VP9 or AV1
  is chosen when a height has no H.264).
- **The app's own downloader has brought no video over 25 MB whole**, so how often the fallback fails on a long
  video is unknown. Through yt-dlp the largest was 181 MB, once.
- **yt-dlp on Windows and macOS** is found the same way (`PATH`) and has not been run there.

## 8. Sources

Read 2026-12-06:
- Create an asset (upload limits, statuses): https://docs.twelvelabs.io/v1.3/api-reference/upload-files/direct-uploads/create
- Retrieve an asset: https://docs.twelvelabs.io/v1.3/api-reference/manage-assets/retrieve
- Create an async analysis task: https://docs.twelvelabs.io/v1.3/api-reference/analyze-videos/create-async-analysis-task
- Retrieve analysis task status and results: https://docs.twelvelabs.io/v1.3/api-reference/analyze-videos/retrieve-analysis-task-status-results
- Sync analysis (the one-hour limit that route has): https://docs.twelvelabs.io/v1.3/api-reference/analyze-videos/analyze
- Pegasus 1.6 (video requirements, languages): https://docs.twelvelabs.io/v1.3/docs/concepts/models/pegasus/pegasus-1-6
