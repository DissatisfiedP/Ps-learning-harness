# What is not implemented

Status: 2026-11-14. This is a one-page inventory; `docs/agent-system-plan.md` is the detailed record
(what is built, why, and the numbered known gaps this file condenses). `docs/architecture.md` §8 is the
build order these items follow.

Everything the 2026-11-09 version of this file listed as "designed, not built" or "half-built" is now
built, except the items below. What remains is mostly **proof**, not code.

## 1. Verification debt (the largest risk)

- **The scratch pad's pen support is proven with one pen only** (`docs/ui-design.md` §7.2.19). WebKitGTK reports a
  pen as a mouse; the shell's `app-pen` bridge (`crates/app/src/pen.rs`) restores pressure, the barrel buttons and
  the eraser. A Wacom AES pen (eraser button, no eraser end) on Wayland confirmed pressure, both buttons and the
  eraser-button guess in the app; no pen with a flip-over eraser end has been tried on Linux, so the guess that a
  different hardware id means an eraser end is unproven (Settings → Pen → "The eraser is" overrides it). Unverified:
  that WKWebView and Android WebView report a pen as `pointerType: "pen"` with the barrel `buttons & 2`, the second
  `& 4` and the eraser end `& 32`, and that `getCoalescedEvents` is there. A drawing sent to a model has not been
  read by a real vision model.
- **A touch-screen pinch on WebKitGTK may still magnify the whole window.** The Map and the plan diagram handle two
  fingers, ctrl+wheel, Safari gestures and the app shell's touchpad `app-pinch`, and `ui/zoomguard.js` cancels any
  other pinch; none of it has run on a real touch screen under WebKitGTK, and `crates/app/src/pinch.rs` only takes
  touchpad pinches (it can't swallow touch events without hiding them from the page).
- **Sync is proven against local servers only.** Git against a temp bare repository, WebDAV against an
  in-process test server: no real host (GitHub, Koofr, Nextcloud), no TLS server, no phone. The mobile session
  lock ran only with an injected platform. libgit2 and OpenSSL are built from source on Android, but nothing has
  synced from a phone.
- **Secure storage is proven on Linux only** (GNOME keyring, live). The macOS/iOS keychain, Windows Credential
  Manager and Android Keystore paths compile but have never run on those systems.
- **Native plugins that run programs were tested against stand-ins.** `sandbox` never ran against a real
  Podman/Docker (none installed here; a fake runtime script stood in), and the practice answer scripts never ran
  against a real `python3` + SymPy (a stand-in `python3` did). `cas`, `repl` and `code-runner` ran for real where
  the toolchain was on `PATH`.
- **The macOS and iOS bundles are unproven on hardware.** CI builds an ad-hoc-signed Apple Silicon DMG and an
  unsigned device IPA; no IPA has been installed and WKWebView rendering has not been checked.
- **The Windows installer has never run.** CI builds an unsigned x64 NSIS installer; it has not been installed, and
  WebView2 rendering, the Credential Manager store and the sandbox/exec plugins are unchecked on Windows. The
  shipping crates pass `cargo clippy -D warnings` cross-compiled for `x86_64-pc-windows-msvc`, but the test suite
  does not compile there (tests use `std::os::unix` symlinks and permissions), so no Windows test job exists.
- **Dictation is proven with one service on one platform** (`docs/dictation.md` §7). The Claude subscription has
  transcribed real speech, recorded in the app on Linux from a development build; its live text was measured from
  a test client and not yet seen in the app. The other seven services are proven against local servers that play
  their part, with no working key or sign-in tried. WKWebView, WebView2, Android WebView and the Nix package's
  WebKitGTK have not recorded. The Claude and ChatGPT subscription routes are undocumented.
- **YouTube reading uses an undocumented interface and has never met a model** (`docs/learning-system.md` §15,
  added 2026-12-06). Videos, playlists and search are read with the requests YouTube's own apps send, with no key;
  YouTube changes them without notice, and the tests run against a local stand-in. Against YouTube itself: eight
  videos, three playlists and one search, from one machine on one day. No model has used `video_search`, listed a
  video in a field guide or planned from a playlist library, and no playlist of several hundred videos has been
  fetched whole.
- **Video analysis has never called its service** (`docs/video.md` §7, added 2026-12-06). The TwelveLabs requests
  are written from its documentation and proven against local servers that play its part; no key was tried, so no
  video has been uploaded or asked about. The download of a video from YouTube ran for real, by the app itself and
  through yt-dlp, on one Linux machine on one day; yt-dlp was run from the module's functions, and inside a whole
  `video_watch` only a stand-in program has run. No model has used `video_watch`, so whether it is kept for
  questions the picture answers is unknown.
- **The new question formats have met scripted models only** (`docs/learning-system.md` §16, added 2026-12-06).
  No real vision model has graded a real drawing through `draw`: how often its marks are right is unmeasured,
  and the benchmark figures quoted in §16 are other people's tasks and models. No real model has written a card
  deck or judged a card answer, so how often a back is wrong, a front gives its answer away in other words, or a
  correct answer in other words is refused is unknown. No real model has written `multi` options. The rule for
  "this screen has a pad that can be drawn on" (not a touch screen without a fine pointer, unless a pen was seen
  or finger drawing is switched on) ran in Chromium only, with the phone and the touch-only tablet emulated; what
  WKWebView, WebKitGTK and the Android WebView report for a pen or a touch-only tablet is unverified.
- **Web images have met no model, and one service** (`docs/learning-system.md` §16, "A real picture, to look at
  or to draw on", added 2026-12-07). The search and download code ran against Wikimedia Commons three times on one
  day; the tools themselves ran against local servers only. Brave was never called: its answer is parsed from a
  hand-written sample, so its field names (`thumbnail.src`, `properties.url`) and the size of its thumbnails are
  unconfirmed. No real vision model looked at a candidate,
  chose one, wrote a rubric about it or graded strokes on it, so whether a model picks a picture in which the asked
  part is visible, keeps to what it can see, or notices labels printed on the image is unknown. The picture sent
  back (strokes over an SVG that embeds a raster `data:` image) was checked in Chromium by the UI check and once by
  hand in WebKitGTK 2.54.1; WKWebView (macOS, iOS) and the Android WebView are unchecked. Licences are not read.

## 2. Designed, not built

- **Practice, remaining pieces** (arch §4.11–4.14): problems are never imported from a past paper (the coach reads
  papers for style and marking and writes its own); no code picks question-bank problems "imported first" (only the
  coach's `library_*` tools exist); an exam timer doesn't survive an app restart until the next command or
  `practice_resume`; FSRS is not refit on the learner's own log.
- **Mobile runtime** (arch §8.7): the app has never run on Android or iOS. The iOS project is generated in CI and
  not checked in; the IPA is unsigned, so installs depend on re-signing. On mobile `pick_folder` refuses
  (tauri-plugin-dialog picks folders on desktop only), so workspaces, folder plugins, reference libraries and image
  sets can't be imported from a phone.
- **A video clip inside the lesson** (`docs/learning-system.md` §15): predict, watch, check. A video is a link that
  opens in the browser at its time. The window's content policy allows no outside frames, and YouTube's player has
  not been tried in any of the app's webviews.
- **Typst artifact renderer** and a **plugin-builder agent**: rejected/optional, absent.

## 3. Half-built seams

- **Graph**: the builder and splitter have never run against a real model (so the Map's split proposals, node
  provenance quotes and the `heuristic` node kind with `attribution`/`scope` are unproven against real output).
- **Reference libraries** (arch §4.27): legacy binary Office files (`.doc`, `.xls`, `.ppt`) and Apple iWork
  packages are skipped as `unsupported`; scans have no text (no OCR — `library_page_image` shows a page to a
  vision-capable researcher, and only on the device that imported the library); search is an index over text, proven
  to equal a full scan and timed at 80 MB, untested at several hundred MB.
- **A session file that was double-encoded** (the 2026-11-10 session `01M723XJ0N…` held `â€¦` for `…` in 73
  lines, first seen in sync commit `eaf6fef`). Traced 2026-11-14: that commit was made on the desktop and changed
  exactly the lines holding non-ASCII text, byte for byte (UTF-8 read as Windows-1252 and written back; key order
  and every ASCII line untouched), in the same commit that replaced 32 graph ops with the field-named graph being
  developed that hour. No harness path transcodes text (session and graph logs are written as bytes or from parsed
  values; the union merge keeps lines verbatim), so this was a hand-run tool on the data repo during development,
  not sync **[inference]**. The session has since been deleted; nothing was repaired.

## 4. Deliberately not built

- **Signed iOS/macOS distribution** (App Store, TestFlight, Developer ID notarization) — needs a paid Apple
  developer account.
