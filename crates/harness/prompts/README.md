# Prompts

Every agent prompt in the harness, how each prompt is assembled, which model role runs it, and the tool contracts the prompts depend on. The design reasoning is in `docs/architecture.md`:
- §4.10: agents and session flow;
- §4.20: sections and plugins;
- §4.21: research;
- §4.22: model roles.

**Status.** The tutor (measure, teach, close), the planner, the coach (stream, set, exam and cards formats), the problem checker, the researcher job and compaction are live: `crates/harness/build.rs` bundles every file here, `src/prompts.rs` composes them as described below, and a file at `<repo>/prompts/<same relative path>` overrides the bundled copy. The old single-prompt `practice.md` is deleted. Exam mode is built (architecture §4.14): `planner/exam.md` makes the planner write `weight` and `practiceOnly` per node, and the coach's exam format (`coach/base.md`, "Formats") writes timed papers with marks and mark schemes; the app, not a prompt, ranks the nodes daily (`crates/harness/src/exam.rs`), keeps the clock and hands the paper in at the deadline. The other jobs are the target set (`docs/agent-system-plan.md`, "Not built yet"); the plugin packages that exist today are in `plugins/` (authoring spec: `docs/plugins.md`).

## Principles

1. **One live agent per conversation with the learner.** The **tutor** measures and teaches in one conversation, so everything it learns while probing is there when it teaches. In practice sessions, the **coach** writes, hints and grades.
2. **The plan belongs to a separate planner.** The tutor can't write or edit the plan; it can only send a `plan_change_request` with evidence. The planner reads the whole conversation (so nothing is lost) and either revises the plan or keeps it. That keeps the approved route from drifting one explanation at a time.
3. **Research is a resource, not a gate.** `goal_set` starts a scope job in the background, and the tutor starts probing at once. The tutor and coach can call the researcher at any point. The only gate is that `probe_done` waits for the scope brief.
4. **Any other separate agent** exists only when separation itself improves the result:

| Reason | Agents |
|---|---|
| It must **not know** something the main agent knows | Problem checker: it reads the problem blind to the target, to test whether the wording gives the target away |
| It would **flood the conversation** with raw material | Researcher (search results, whole documents), demo builder (HTML + test loops), figure maker (SVG + renders) |
| Its **input isn't the conversation** | Graph builder (also processes imported files), topic splitter (works on one topic) |

Jobs never touch the conversation. They get their own small input, return one structured result, and end. Their result shows up as a message.

## Session flow

```mermaid
stateDiagram-v2
  [*] --> Measure
  state Measure {
    [*] --> Goal
    Goal --> Probe: goal_set (scope job starts in background)
    Probe --> Probe: brief arrives → re-aim; research any time
  }
  Measure --> Plan: probe_done (needs the brief)
  Plan --> AwaitApproval: planner plan_write
  AwaitApproval --> Plan: learner asks for changes
  AwaitApproval --> Teach: learner clicks Approve
  Teach --> Teach: section_done → next section (mode and plugins switch)
  Teach --> Plan: plan_change_request (tutor) or learner edits the map
  Plan --> Teach: plan_keep, or a minor change with a notice
  Plan --> AwaitApproval: goal changed or sections removed
  Teach --> Close: last section done
  Close --> [*]
  Close --> GraphBuilder: background
```

Measure, Teach and Close are the tutor's. Plan is the planner's.

## The agents

| Agent | Files | Talks to the learner | Runs | Model role | Ends with |
|---|---|---|---|---|---|
| **Tutor** | `tutor/base.md` + `tutor/phases/{measure,teach}.md` (+ `tutor/hunt.md` while a hunt is active) + `tutor/modes/<mode>.md` + the active plugins' `prompts/tutor.md` | yes | Whole teaching session, except planning | Tutor | `session_end` |
| **Planner** | `planner/base.md` (+ `planner/exam.md` when `purpose = exam`) | through the plan card | After `probe_done`; on a learner change request; on `plan_change_request` | Planner | `plan_write` or `plan_keep` |
| **Coach** | `coach/base.md` + the active plugins' `prompts/practice.md` | yes | Whole practice session | Tutor | `problem_conclude` per problem; in a card deck, `cards_grade` for the answers code could not match |
| Researcher | `jobs/researcher.md` | no | `scope` on `goal_set`; `verify`, `scope` and `source` on request from any agent | Reader | `brief_submit` |
| Problem checker | `jobs/problem-checker.md` | no | After each `problem_commit`: turn 1 blind, turn 2 told the target | Planner | `audit_submit`, `necessity_submit` |
| Graph builder | `jobs/graph-builder.md` | no | Over the teaching not yet extracted: after a tutor turn once 4,096 new tutor tokens have accumulated, after `session_end` for the rest, and on demand through `graph_build` (from 1,024) | Librarian | `graph_submit` |
| Topic splitter | `jobs/topic-splitter.md` | via a suggestion card | When a topic passes ~30 nodes | Librarian | `split_suggest` |
| Demo builder | `jobs/demo-builder.md` | no | On `demo_request` | Builder | `demo_submit` |
| Figure maker | `jobs/figure-maker.md` | no | On `figure_request` | Builder | `figure_submit` |

**Compaction is a turn, not an agent.** Once the conversation passes 20% of the context window, the live agent gets `compaction.md` as the instruction for one turn. The notes it writes replace the older turns. The turn runs on that agent's own role.

Things that are code, not agents:
- the scheduler;
- the phase machine and every gate (§4.10);
- grading of `choice` and `multi` questions;
- the verdict of a drawing, derived from the agent's marks on the committed criteria;
- the match of a card answer with its committed back;
- environment checks;
- community detection for the topic splitter;
- the plan card's map layout.

## Model roles

The learner picks a model per role in Settings. The harness maps agents to roles. Only **Tutor** is required; every unset role falls back to the Tutor model.

| Role (Settings label) | Runs | Needs | Guidance text shown |
|---|---|---|---|
| **Tutor** · heavy · *talks with you* | tutor, coach, their compaction turns | tool calling; strong reasoning; ≥128k context | "Your best model. Learning quality depends on it most." |
| **Planner** · heavy · *thinks rarely, deeply* | planner, problem checker | tool calling; strongest reasoning; effort high by default | "Best reasoning model, high effort. Called rarely." |
| **Reader** · light · *searches and reads* | researcher, session titles | tool calling; long context (≥200k recommended); vision optional | "Fast, cheap, long context. Vision reads scans." |
| **Librarian** · medium · *keeps your knowledge graph* | graph builder, topic splitter | tool calling; reliable structured output | "Not the cheapest: its mistakes stay in your graph." |
| **Builder** · medium · *code and visuals* | demo builder, figure maker | tool calling; strong coding; vision for figures | "Good coding model. Figures need vision." |

## Composition

**Tutor system prompt**, in order:
1. `shared/voice.md`, `writing.md`, `accuracy.md`, `learner-signals.md`, `questions.md`, `formatting.md`, `learner-files.md`, then `shared/workspace.md` when the session has an attached workspace.
2. `tutor/base.md`, with:
   - `{{session_state}}`: the pinned goal record, field brief, probe map, plan and current section, platform, and `## Learner state` (built by `graph::read::learner_state` from the learner's knowledge graph each turn: node and topic counts, the topic tree with nodes homed per topic, then up to eight nodes whose id, title, statement or home matches the goal record's words, each with the learner's record; ≤ 1,600 characters, "no graph yet" when the graph is empty; the planner gets the same block), then a `## This device` section when this device lacks something: on mobile, the desktop-only plugins the session used (their tools and fragments are left out; `docs/sync-build.md`, "Sessions on mobile"), and on any device, a folder attached on another device ("The folder `<name>` is attached on another device; its files aren't available here.");
   - `{{phase}}`;
   - `{{phase_instructions}}`, filled from the phase file.
3. Inside the phase file:
   - **measure:** `{{plugin_catalog}}` (one manifest line per installed, enabled plugin available on the platform, the planner's catalog), so the tutor can ask for a tool before the brief names one; `{{active_plugins}}` from the plugins the tutor asked for while measuring (`plugin_request`), each package's `prompts/tutor.md`. Empty until it asks.
   - **teach:** the section header fields (including `section.notes`, written by the planner), `{{mode}}` from `tutor/modes/<section.mode>.md`, and `{{active_plugins}}` from the section's active **plugin packages** (each package's `prompts/tutor.md`) plus any granted mid-section. Learning-system flags add more (see below): `section.targetLevel`, `section.learnerNote`, `section.knownNote` (with `known_section`), and `{{hunt}}` = the body of `tutor/hunt.md` with `{{hunt.state}}` filled (with `hunt_active`).

**Planner system prompt:**
1. `shared/accuracy.md`, `learner-signals.md`, `learner-files.md`.
2. `planner/base.md` with `{{session_state}}`, `{{plugin_catalog}}` (one manifest line per installed, enabled plugin available on the platform) and `{{exam_mode}}` (`planner/exam.md` or empty).

Its **messages** are the session conversation (the same messages the tutor sees, compacted the same way), followed by the request it is answering: the initial plan, a learner change request, or a `plan_change_request`.

**Coach system prompt:** `shared/voice.md`, `writing.md`, `accuracy.md`, `learner-signals.md`, `formatting.md`, then `coach/base.md` with `{{session_state}}` (built by code, `practice/coach.rs`: format, targets with layers, R and open misconceptions, the app's `next:` requests with their hosts, host candidates, the open problem **with its committed solution** so compaction can't lose the answer key, held nodes, surfaces used, outcomes so far, the retest list, calibration; in a card deck, no host candidates, and every card still open with its front, its committed back, the accepted variants and the learner's answer, `practice/cards.rs`), then `## Plugins you may use for this problem` with the `practice` fragments of the plugins active when the target was taught (tools scoped `practice` are offered too), then the libraries paragraph. Flags: `mermaid`, `calibration` (when the block exists), `draw`, `cards`. The **problem checker** gets `jobs/problem-checker.md` cut at `## Turn 2`: the first half is its system prompt, the second is posted after `audit_submit`, so the target's name is never in the first turn.

**The learner's writing instructions** (`shared/writing-style.md`, with the `writing_style` flag): the text the learner saved in Settings → Learning ("How I should write to you": the language, how plain or advanced the wording is, the layout), as `{{writing_style}}`. It is the last shared fragment of the tutor, planner and coach prompts, before the agent's base, and is left out whole when the setting is empty. It overrides the voice, writing and formatting rules where they disagree, never accuracy, grading or the method; a request made inside the session wins over it. The setting is read on every compose (`Harness::apply_writing_style`), so a change reaches every session, old ones too, on its next turn. It lives in the device's `settings.json` (`writingStyle`, at most 2,000 characters) and is not synced.

**Jobs:** their own file, with `{{task}}` and the other placeholders filled from the job record.

**Reference libraries** (`shared/library.md`, architecture §4.27): appended to the tutor, planner and researcher system prompts after composition, **only when `<repo>/library/` holds a library**, so a learner without one pays nothing. `{{libraries}}` is one line per library (name, id, topic, description, file counts by kind, scans without text), libraries linked to the session (a `library` attachment) first, at most 12. Its per-agent paragraphs are flag blocks set by the caller: `tutor` (question banks are for calibrating coverage, difficulty and format; write original questions unless the learner asks for bank ones; follow question-writing guides), `planner` (align sections to exam outlines), `researcher` (libraries before the web), `coach` (the same rule as the tutor, for when the coach is built).

**Caching.** Shared fragments and agent bases come first and never change within a session, so providers that cache by prefix keep them. Phase and section parts change only at phase changes, section boundaries, plan revisions and plugin grants, never turn by turn.

Fragments wrapped in `{{#flag}} … {{/flag}}` are included only when the flag is set; an unset flag drops the block without error, and placeholders inside a dropped block are never required.

| Flag | Set when | Design |
|---|---|---|
| `mermaid` | every tutor and coach compose: the UI renders Mermaid. The planner never sets it (its text has no Mermaid) | arch §4.24 |
| `workspace` | per tutor compose: the session has an attached workspace folder (adds `shared/workspace.md`, fills `{{workspace_name}}`) | arch §4.25 |
| `message_send` | per tutor compose: the Tutor model is on the Anthropic wire, where reply text written before a tool call can come back as unreadable reasoning. Adds the "How your words reach them" rule to `tutor/base.md` and the `message_send` tool | `docs/claude-subscription.md` |
| `writing_style` | per compose (tutor, planner, coach): the learner saved writing instructions in Settings. Adds `shared/writing-style.md` and fills `{{writing_style}}` (a `{{` in the learner's text is split so it can't read as a placeholder) | `docs/ui-design.md` §7.7.7 |
| `levels` | target levels are built | `docs/learning-system.md` §2 |
| `starting_point` | the starting-point setting is built: `tutor/phases/measure.md` asks for it, and `planner/base.md` starts `unprobed`/`new` strands at the field's roots | §3 |
| `plan_controls` | plan-card controls and known sections are built | §4 |
| `known_section` | `plan_controls` is on **and** the current section has `assumedKnown: true` (per compose) | §4 |
| `hunts` | hunts, debriefs, heuristics and the frontier are built | §5 |
| `hunt_active` | `hunts` is on **and** the current section's hunt is enabled and not skipped (per compose) | §5 |
| `field_guide` | discourse and venues in briefs, plus the close guide, are built | §6 |
| `calibration` | the calibration summary is built | §7 |
| `branch` | per compose (tutor and planner): the session teaches one track of a plan split into `tracks` (its state has `branch`). Adds the teach-phase "one branch" block (own track only, revision sections, the hand-off close) and the planner's "revise only this track" rule. The tracks guidance itself is unconditional | architecture §4.26 |
| `predict_again` | per tutor compose: the plan's depth is `deep`. Adds the teach-phase "ask again before you teach" block: a prediction that falls short gets a follow-up prediction while the learner's reasoning moves. Every other plan (`pass`, `solid`, or no depth named) keeps one prediction per step | `docs/learning-system.md` §14 |
| `video` | per compose, tutor (measure only), planner and researcher, the agents that work out what is to be learned: a TwelveLabs key is set. Adds "Having a video watched, rarely" to `tutor/phases/measure.md`, "A video's picture" to `planner/base.md` and "Having a video watched" to `jobs/researcher.md` (only for what the picture holds; captions first; `visualNeed`), and the `video_watch` tool. The teaching tutor never has it | `docs/video.md` |
| `draw` | per compose, tutor (measure, teach) and coach: `Harness::draw_available()` is true, that is, the UI reported a scratch pad that can be drawn on (`set_scratch_pad`) **and** the Tutor model is not known to lack vision; for the coach also only in a one-at-a-time (`stream`) session. Adds "When the answer is a picture" to `shared/questions.md` and the **Draw** type to `coach/base.md`. The same value puts `draw` and its fields into the tool schemas, so the text and the schemas cannot disagree. One field outlives the flag: `criteria` stays on `verdict_record` / `problem_conclude` while a drawing already sent waits for its verdict | `docs/learning-system.md` §16 |
| `cards` | per coach compose: the session is a card deck (`format: cards`). Adds the **cards** entry to "Formats" in `coach/base.md`; the coach then has `cards_commit` and `cards_grade` and no `problem_commit` / `problem_conclude`. The tutor never sets it | `docs/learning-system.md` §16 |

The learning-system flags gate **behavior** (what the model is told to do). Turn each one on in the same change that builds its code and session-state fields. With all of them off, the prompts compose as they did before these features were written.

**What they add besides text.** Flags also gate data inside `{{session_state}}`: with `levels` the probe map carries each strand's `levelReached` and plan lines carry `aim: <level>`; with `plan_controls` and `hunts` those lines also carry `known` and `hunt: <state>`, and the goal and plan records carry `depth`, `explore`, `startingPoint`, `minutesPerSitting` and `style`; with `field_guide` a `## Field guide` block lists each venue as `kind  name — useful now` or `— useful once you hold: <entryLevel>`, and each strand in the brief carries `discourse`; with `calibration` a `## Calibration` block gives the buckets and the notes sentences, both written by code.

**New placeholders.** All are always set, so a block that is dropped never has to be supplied: `section.targetLevel` (`(none)` when the section has none), `section.knownNote` and `section.learnerNote` (empty strings when the learner wrote none), and `hunt` with `hunt.state` — `tutor/hunt.md` is not composed on its own. The tutor gets it pre-rendered with `hunt.state` (`ready` | `out` | `returned` | `skipped`) and inserts it at `{{#hunt_active}}{{hunt}}{{/hunt_active}}`; the planner gets the same value so a prompt that mentions it never fails to render.

## Tool contracts

Tools are scoped by agent and phase. A tool that is absent is never described to the model.

| Tool | Who / phase | Arguments → result |
|---|---|---|
| `choice_ask` | tutor (all phases) | `{ question, options[], recommended? }` → a choice or free text |
| `question_ask` | tutor: measure (`probe`), teach (`predict`, `check`) | `{ role, nodeId?, strand?, format: free \| choice \| multi (\| draw), prompt, options?, answer?, answers?, rubric?, figure?, explanation?, view? }` → `{ questionId, answer, thinking, thinkingWhileReading?, sketches?, confidence?, dontKnow, verdict? }`. `answer` is required for `free`, `choice` and `draw` (the gate asks for it; the schema's `required` list does not, because `multi` commits `answers`). **`multi`**: three to six distinct `options`, `answers` = the exact text of every right one (at least one, each an option, at least one option left out); no `view`, no `check`. The learner's payload is `{ answers[] }`; the result adds `answers` (the options chosen), `missed`, `wronglyChosen` and the `verdict` code derives: `correct` (the same set), `partial` (only right ones, one missed), `wrong` (a wrong one chosen). **`draw`** (in the schema only with the `draw` flag; refused as an unknown format without it): role `probe` or `check`, `rubric: [{ id, criterion, essential }]` of two to six criteria with at least one essential, optional `figure` (the id of an artifact of this session with an SVG picture, laid under the learner's strokes); no `view`, `check`, `options` or `answers`. Its answer must carry a sketch `in: answer` (or be "I don't know"). `sketches` is `[{ in: reasoning \| answer, path }]`: drawings from the learner's scratch pad, one per place; the replay sends each as an image in a user message right after the tool result, labelled with where it belongs (or a line saying it wasn't sent, to a model without vision). A drawing in `answer` may stand in for typed text. `questionId` is the id `verdict_record` and `probe_done.evidence` use. In teach, `nodeId` must be in the current section. With `levels`: `level: explain \| use \| analyze \| design`, in the measure schema's `required` list and offered by the teach schema (a `predict` carries none); the gate refuses a `probe` or `check` without one. Refused while the latest answered `probe` or `check` has no verdict, and when the learner already answered a question with the same prompt (except in a `perceptual` section or a view task; a question set aside may be asked again). `view: { artifactId, task, target }` makes an artifact's view the answer surface: refused unless `task` is non-empty, `target` is an object, the artifact is in this session, its plugin is installed **and enabled**, lists this device's platform, and its view has `answer = true`. `target` is the grading target, committed in the call op and never shown. A view question's result is `{ questionId, artifactId, answer, view }`: `answer` is what the view submitted, `view` the plugin's `grade` result (`{ correct, detail }`); `verdict_record` is still yours |
| `verdict_record` | tutor: measure, teach | `{ questionId, verdict: correct \| partial \| wrong, note, misconception?, criteria? }`. `note` is the tutor's diagnosis for the planner, compaction and its own later turns; the UI shows only the verdict, and the tutor's reaction to the answer is its next message text. Refused for a `choice` or `multi` question (the app graded it). For a `draw` question (`criteria` is in the schema only with the `draw` flag): `criteria: [{ id, mark: met \| partly \| missing, seen }]` must hold exactly one entry per id of the rubric committed in the `question_ask` call, with `seen` (≤ 300 characters) for `met` and `partly`; code derives the verdict (every essential criterion `met`: `correct`; no essential one `met` or `partly`: `wrong`; otherwise `partial`) and refuses a `verdict` that differs, and refuses any verdict while the Tutor model is known to lack vision. The outcome is recorded with `grader: vision` and `score`. The UI shows each mark with `seen`. `criteria` on any other question is refused |
| `message_send` | tutor: measure, teach, close, only with the `message_send` flag | `{ message }` → `Shown to the learner.` The text is appended as an assistant message tagged `sent` (what the UI, the transcript and the graph builder read); the model's history keeps the call. Does not end the turn. A `question_ask` or `choice_ask` in a reply whose prose came back as hidden narration, with no `message_send` before it, is refused (at most twice per turn) with `not asked: … Send the complete feedback and explanation with message_send, then make this call again.` |
| `video_watch` | tutor: measure; planner; researcher. Only with the `video` flag | `{ url, question, visualNeed, from?, to? }`. `url`: a YouTube video or a direct link to a video file; `visualNeed`: what the question needs from the picture (fewer than three words is refused); `from`/`to`: seconds or `4:10`. The video is downloaded within the learner's rules (Settings → Video), uploaded to TwelveLabs and asked about. Tutor: an acknowledgement, then a `[video notes]` message (job kind `video`, tag `video-notes`). Planner and researcher: the notes as the result, at most two videos a run each |
| `workspace_write` | tutor: teach, only when a workspace is attached | `{ path, content }` → `Wrote <path> (<n> bytes) in the workspace. The learner may edit it in their own editor; re-read before relying on it.` `path` is relative to the workspace; folders are created; nothing is ever deleted; text only (binary extensions refused), ≤ 256 KiB; an existing file is overwritten only when its sha256 matches your last `file_read` or `workspace_write` of it, otherwise the error tells you to `file_read` first. Called on a device with no folder for the session (e.g. one attached on another device): refused with "no workspace is attached to this session" |
| `research_request` | tutor, coach (all phases) | `{ kind: verify \| scope, question, context }` or `{ kind: source, path, question }` → ack; the brief arrives as a message. Several can run at once |
| `research` | planner | Same arguments; **blocks** and returns the brief as the tool result |
| `file_find`, `file_read` | tutor, planner, coach | Read-only access to the learner's files: `file_find { pattern }` (name fragment or glob) → paths; `file_read { path, lines? }` → text (≤ 256 KiB), or a PDF's pages tagged `[p.3] …` (a scan's page says it has no text layer) |
| `library_list`, `library_search`, `library_read` | tutor (all phases), planner, researcher (coach and problem checker once they have a tool loop) | Read-only access to the reference libraries' synced text (`library.rs`): `library_list { library?, kind? }` → each library with its files grouped by kind (`question-guide`, `question-bank`, `guide`, `notes`, `reference`), pages, and which have no text; `library_search { query, library?, kind? }` → up to 20 best lines, ≤ 3 per file, as `<library>/<file>:<line> [p.N] (kind) — snippet` (every word a case-insensitive term; more distinct terms, the whole phrase, and terms in the file's path or title rank higher); `library_read { path: "<library>/<file>", from?, to? }` → that line range of the extracted text (PDF pages tagged `[p.N]`), ≤ 256 KiB, ending `[more: continue with from=N]` when there is more. A scan with no text layer, an unreadable file, an unknown library or a path outside the index is refused with the reason |
| `graph_search`, `graph_read` | tutor: measure, teach; planner | Read-only access to the learner's knowledge graph (`graph::read`): `graph_search { query }` → up to 20 matching nodes and topics, each node with id, home, title, statement and the learner's record (` · checks 3✓ 1✗` when imported evidence exists, ` · session 2026-10-02` = who recorded it and when); `graph_read { id }` → one node (kind, home path, statement, `requires` prerequisites, what needs it, other relations, evidence incl. its home topic's checks, aliases) or one topic (path, checks, subtopics with node counts, up to 40 nodes with their record); an alias resolves to the merged node. Both always listed; on an empty graph both return "The knowledge graph is empty: …". `graph_submit` stays builder-only |
| `learner_nodes` / `review_queue` | UI only (Tauri commands) | Not agent tools. `learner_nodes` → each graph node's FSRS memory, shown layers and open misconceptions (the Map card); `review_queue { utcOffsetMinutes? }` → nodes below 0.9 retention, load-bearing first (`reason: "due"`), then nodes taught on an earlier local day and never practised (`reason: "unpractised"`; `docs/learning-system.md` §13.4). The agents see the same record as a tag on node lines in `graph_search`, `graph_read` and `## Learner state` (` · held (R 0.97; shown recall)`, `due for review`, `not yet recalled`, ` · misconception <date>: <text>`). The coach's `next:` request may name `unpractised` as why a target was chosen |
| `goal_set` | tutor: measure | See `tutor/phases/measure.md`; starts the `scope` job. An exam goal's `exam.date` must be `YYYY-MM-DD` or absent (the refusal names today's date). With `levels`: purpose adds `course`, `depth: pass \| solid \| deep` (default `solid`); with `hunts`: `explore: off \| suggest \| on` (default `off`, forced `off` for `course`/`exam`); with `starting_point`: `startingPoint: measure \| quick \| new` (falls back to the device setting, else `measure`) |
| `preference_add` | tutor: measure, teach, close | `{ instruction, replaces? }` → appends the instruction to the goal record's `preferences` (a new `goal` op; `replaces` drops an earlier one with that exact text), so the pinned session state carries it every turn. Refused before `goal_set` |
| `probe_done` | tutor: measure | See `measure.md`; refused while a question is open or before the scope brief has arrived. On success the planner runs. With `levels`: each strand carries `levelReached: none \| explain \| use \| analyze \| design`. With `starting_point`: zero probe questions allowed for `new` (strands `unprobed` with `reason: "new"`), at most five for `quick` (`reason: "skipped"` for the rest) |
| `plan_write` | planner | See `planner/base.md`. A section's `plugins` may name a plugin that isn't installed only if a cached registry index lists it; code then sets that section's `needsInstall` (the model cannot). Learning-system section fields: `targetLevel`, `assumedKnown`, `knownNote`, `learnerNote`, `hunt { available, reason }`; refused if `hunt.enabled` is set, or `hunt.available` while explore is `off`. Optional `tracks: [{ id, title, sectionIds, after }]` (architecture §4.26): refused unless ≥ 2 root tracks, every merge track joins ≥ 2 tracks, exactly one final track, each track feeds at most one merge, `after` acyclic and known, every section in exactly one track, and node `requires` stays on its own track or on tracks merging into it; refused after the first approval of a plan without tracks. In a branched session: refused unless the tracks' ids, titles and `after` and the other tracks' `sectionIds` are unchanged. `revision: true` marks the app's revision section; the planner may only keep one unchanged |
| `plan_keep` | planner | `{ reason }`; answers a change request without changing the plan |
| `plan_ask` | planner (with `plan_controls`) | `{ question, options[] }`; one question on the plan card, with the learner free to write their own answer. Calling it **ends the planner run** without a delivered notice; `answer_plan_question` starts a fresh run with the answer |
| `plan_change_request` | tutor: teach | `{ reason: learner \| missing-foundation \| ahead \| detour \| probe-wrong, evidence, learnerWords? }` → ack; the planner's answer arrives as a message |
| `plugin_request` | tutor: measure, teach | `{ plugin, reason }` → granted, "already active", or refused (unknown, turned off by the learner, not on this platform, limit of three). For a plugin the device can't run yet but could (listed by a cached registry index for this platform and not installed, or built in and waiting for consent): a `pluginOffer` op, and the result tells the tutor the learner is being asked; refused if the learner already declined it there. The device shows the consent screen from `sessionState.installOffers` (`action: install \| enable`); the decision (`resolve_install_offer`) grants the plugin or records the refusal, and reaches the tutor as a `[plan update]` message when no question is open |
| `plugin_search` | planner; tutor: measure | `{ query }` → JSON array of up to five matches the device can't use yet (every whitespace-separated term must appear in id, title, description or use_when; only entries listing this device's platform): built-ins waiting for consent (`builtIn: true`), then uninstalled plugins from the configured registries' cached indexes (`registry`), each with `id`, `title`, `description`, `useWhen`, `avoidWhen`, `platforms`, `permissions`, `version`; or a one-line "no plugin matches" message. Read-only; never fetches; installing or allowing is the learner's action |
| `section_done` | tutor: teach | `{ sectionId, evidence, carryOver }`; refused while a section node lacks a passing check. With `levels`: also needs one passing check at `level ≥ targetLevel`, and that check must be a delayed re-check: its node has an earlier answered check and, in a section of several nodes, at least one other question was answered between the two (a known section and a merge's revision section are exempt). A known section closes on one passing check at its target level. In a branched session the next section is the next one of its own track; after its last, a track that feeds a merge gets a hand-off instruction instead of the plain close |
| `session_end` | tutor: teach, close | `{}`. After the last `section_done` the phase is Close and the tutor writes the close, then calls it. In a branched session the result adds what happens next: the merge session was created (this was the last input) or which branches it still waits for |
| `hunt_send` | tutor: teach | `{ sectionId, question, lookAt: [{ kind: forum \| datasheet \| lecture \| video \| paper \| docs \| person, venue?, why }], bringBack: [string] }`; `huntId` is the call id. Refused unless the current section's hunt is available, enabled, not skipped, and has had no `huntSend` yet. Listed in every Teach turn; what the model is *told* about hunts arrives only with `hunt_active` |
| `debrief_record` | tutor: teach | `{ huntId, claims: [{ claim, source?, verdict: correct \| partial \| wrong \| tip \| offroute, note, attribution?, scope? }] }`; refused without a `huntReturn` for that `huntId`; teaching questions in a hunted section are refused until it's recorded. Listed in every Teach turn, described with `hunt_active` |
| `frontier_park` | tutor: all phases | `{ topic, why }` → appends `{ op: "frontier", opId, at, topic, why, from: { sessionId, huntId? } }` to `<repo>/frontier.jsonl` (created on first use). Listed in every phase; its instructions reach the model with `hunts` |
| `problem_commit`, `problem_conclude` | coach, every format but a card deck | See `coach/base.md`. In an exam paper `problem_commit` also requires `marks` (1–40) and the mark scheme as `rubric`, and `problem_conclude` requires `marksAwarded` (0 to the marks; a correct answer earns all of them, `dontknow` none). With the `draw` flag (a one-at-a-time session, a pad on this screen, a model that can see) `problem_commit.type` also takes `draw`: it needs a `rubric` of two to six criteria (at least one essential) and a `finalAnswer` saying what a correct drawing shows, and takes no `check` or `marks`; `problem_conclude` then takes `criteria: [{ id, mark, seen }]`, one per committed criterion, required for `correct`, `partial` and `wrong`. Code refuses those verdicts before a submission carried a picture, derives the verdict from the marks as for `verdict_record` and refuses one that differs; the outcome has `grader: vision` and `score`. Without the flag `draw` is an unknown type and `criteria` is refused |
| `cards_commit` | coach, card deck only | `{ cards: [{ problemId, front, back, accept? }] }`: the whole deck in one call, checked as a whole (every problem in one refusal, nothing committed on failure): exactly one card per `problemId` of the app's request; `front` 1–300 characters, `back` 1–200, `accept` at most six entries of 1–200; the back (four characters or more, compared without case, spacing and end punctuation) must not occur in the front; no false start in either side. On success every card is committed and posed and the turn ends. No answer script and no checker job run |
| `cards_grade` | coach, card deck only | `{ grades: [{ problemId, verdict: correct \| partial \| wrong, missClass?, misconception?, note? }] }`: the coach's judgement of the answers code could not match, each against the committed back. Refused while a card is unanswered. Checked as a whole, then applied: every listed card is answered and still open, none twice, and each grade passes the `problem_conclude` rules (a miss needs `missClass`, a structural one its `misconception`). A card left out stays open and the result says how many are |
| `audit_submit`, `necessity_submit` | problem checker | See `jobs/problem-checker.md` |
| `web_search`, `page_fetch`, `video_search`, `source_outline`, `source_search`, `source_read`, `source_page_image`, `brief_submit` | researcher | See `jobs/researcher.md`; search via `crates/research-search` (Brave → Wikipedia); `page_fetch` returns a PDF's page-tagged text and a YouTube video's captions tagged by time (`src/youtube.rs`; `&t=` in the link starts further in); `video_search { query }` lists up to ten YouTube videos with link, channel, length, views and age; and `source_page_image { path \| url, page }` attaches one scanned page's image (≤ 4 per run) |
| `message_read` | graph builder | `{ from, to? }` (to defaults to the last) or `{ index }` → those messages of the prompt's numbered list, whole, each headed `<n>. <who>:`; a number outside the list is refused with the valid range. The log records "read messages <from>–<to>", not the text |
| `graph_search` | graph builder | `{ query }` → up to 20 graph nodes and topics matching the query, with ids, titles and homes. Read-only |
| `graph_submit` | graph builder | See `jobs/graph-builder.md`. A node's or edge's `provenance` is `{ type: session \| import \| hunt \| learner \| builder, sessionId?, huntId?, quote?, at? }`; the app fills in the run's `sessionId` and `at` when the model leaves them out, and a missing provenance is `{ type: "builder", sessionId, at }`. `quote` is the transcript sentence the claim rests on, verbatim; the Map's card shows it under "Where this came from" |
| `split_suggest` | topic splitter | See `jobs/topic-splitter.md` |
| `demo_test`, `demo_submit` / `figure_render`, `figure_submit` | demo builder / figure maker | See their files |

## Plugins

A plugin is a **package**, not a prompt file: `plugin.toml` (manifest), `src/*.luau` (tools), `schemas/*.json`, optional `views/*`, required `tests/*.luau`, and `prompts/<agent>.md` — one Markdown fragment per agent allowed to use the plugin. Full authoring reference: **`docs/plugins.md`**. Packages live in `plugins/` in this repo (the reference `circuit`) or are installed from a registry; they are read from disk, not bundled by `build.rs`, so a learner's prompt override cannot replace a plugin fragment. The old `prompts/plugins/*.md` manifest convention and its loader are removed; nothing in this folder describes a plugin any more.

What the prompts depend on:

- **Catalog lines.** The planner, and the tutor while measuring, see one line per installed, enabled, platform-available plugin: title, id, tool names, platforms, `use_when`, `avoid_when`, `cost`.
- **Fragments.** While a plugin is active in the current section (or while measuring, once the tutor asked for it there), the tutor gets its `prompts/tutor.md` in `{{active_plugins}}` in Measure, Teach and Close. The coach gets the `prompts/practice.md` of the plugins that were active when the problem's target was taught (the scheduler records them in the problem's plan). Nothing from an inactive, disabled or missing plugin reaches a prompt.
- **Tools.** In Measure and Teach, the active plugins' tools scoped to `tutor` are added to the tool list with the manifest's names and JSON Schemas. A tool name starts with `<id>_` (dashes → underscores), e.g. `circuit_draw`. A plugin error comes back as a tool error starting `plugin error:`; result text is capped at 16 KiB. The call op records the plugin's id and `platforms`. On mobile, a call to a plugin known not to run there is refused with "`<id>` only runs on desktop; teach without it", and the session locks on that device after the turn unless the learner already chose "Continue here anyway" (`docs/sync-build.md`, "Sessions on mobile").
- **Install offers.** A plugin wanted where the session is (the current section's plan plugins, or one the tutor asked for) that this device can't run yet adds a line to `## This device`: "`<id>` isn't installed on this device; the learner has been asked to install it. Work without it until you are told it is active.", or for a built-in waiting for consent "`<id>` is built in but off on this device until the learner allows it; they have been asked. …". A declined one adds "The learner turned `<id>` down. Don't ask for it again here." Once it can run it is granted at the start of the next tutor turn.
- **Artifact handles.** A tool declared `artifact = true` stores its figure as an `artifact` op (with the plugin's `platforms`) and its result ends with one line: `artifact: <id> — place it once with ![a short description](artifact:<id>) next to the sentence that refers to it`. The model places it with that Markdown image syntax; `shared/formatting.md` carries the placement rule. An unplaced artifact is appended after the turn's message. A `question_ask` view is refused for an artifact whose plugin doesn't list this device's platform.

Agent scoping today: `tutor` and `practice` are accepted in a manifest; `practice`-scoped tools go to the coach. `coach`, `figure-maker`, `demo-builder` and `problem-checker` are reserved names: the loader rejects them (practice is the manifest's name for the coach). The planner never receives plugin tools except its own `plugin_search`.

Limits the loader and planner enforce:

- at most **three tools per plugin**;
- fragments of at most **250 words** (target about 200);
- at most **three plugins per section**, plus the core tools;
- a plugin only counts as active when it is installed, enabled and lists the current platform. A built-in native that declares a permission (`exec`, `net`, `fs-read`) is **disabled until the learner allows it** behind the consent screen: in Settings → Plugins, or when the tutor asks for it or the plan lists it for the section reached. Until then the planner's catalog doesn't list it; `plugin_search` does.

The learner sees each section's plugins as checkboxes on the plan card (`docs/ui-design.md` §7.2.9) and can remove them before approving; an uninstalled plugin proposed by the planner shows an install chip instead (§7.2.16).

| Plugin | Gives | Platforms | Status |
|---|---|---|---|
| `circuit` | `circuit_draw` (schematic artifact + solved values: R, C, L, independent and dependent sources, op-amps; node letters, current and voltage marks, paths, loops, crosses), `circuit_solve` (values only; both also give powers, series/parallel groups and, on request, nodal equations, superposition and Thevenin/Norton), view with sliders and switches, answer mode | desktop, mobile | Built, reference (`plugins/circuit/`); not bundled into the app |
| `sandbox` | Container lab with a terminal card: `sandbox_start { scenario, image? }` (artifact; scenarios `permissions`, `find-the-flag`, `harden-sshd`, `stop-the-service`), `sandbox_observe { since? }` (the learner's commands and output), `sandbox_check { checkId }` (the scenario check, run in the lab; answer mode runs it on Submit); one lab per chat | desktop | Built in; native, `exec`, off until enabled (`plugins/native/sandbox.rs`); tutor and practice (≤ 250-word fragments `sandbox/prompts/`) |
| `code-runner` | Write, fix, read and error tasks graded by tests: `code_runner_task { language, kind, prompt, starter?, solution?, tests, predictFirst? }` (artifact + answer-mode view; the tutor asks with `question_ask { view: { artifactId, task, target: {} } }`; grading re-runs the learner's code against the committed tests; python, javascript, typescript, sql, bash, only where installed) | desktop | Built in; native, `exec`, off until enabled (`plugins/native/code_runner.rs`); tutor and practice |
| `repl` | `repl_eval { lang, input }` (the tutor's own persistent session: it checks its claims), `repl_task { lang, prompt, check }` (artifact + answer-mode view; `check` is evaluated in the learner's final session state); python, javascript, sql, nix | desktop | Built in; native, `exec`, off until enabled (`plugins/native/repl.rs`); tutor and practice |
| `cas` | `cas_check { code }` (a short SymPy program; the tutor checks its own derivations and numbers) | desktop | Built in; native, `exec`, off until enabled (`plugins/native/cas.rs`); tutor and practice. Needs python3 with SymPy |
| `live-search` | `live_search_web` (numbered sources), `live_search_fetch` (readable page text, URL-guarded; a YouTube link reads as the video's captions tagged by time), `live_search_images` (artifact: numbered images embedded as `data:` URIs; captions, source pages and credits in the text) | desktop, mobile | Built in; native, `net` (`plugins/native/live_search.rs`); tutor only |
| `image-set` | Labeled image drills: `image_set_list` (sets in the data repo's `image-sets/`, folder = label), `image_set_drill` (artifact + answer-mode view; the text ends `target: {…}`, which the tutor copies exactly into `question_ask`'s `view.target`; grading returns per-item results, each with its `images`, and `confusions`), `image_set_show` (with `look: true` the model gets one or two set images with an A–D × 1–4 cell grid; without it, a static artifact: each image under its label with the marked cells outlined and a note on the outline) | desktop, mobile | Built in; native, `fs-read` (`plugins/native/image_set.rs`); tutor and practice |
| `argument-map` | Pinned premise/objection card: `argument_map_show` (artifact; `blanks` for the learner to fill in) | desktop, mobile | Built, Luau (`plugins/argument-map/`); published through the default registry like `circuit`, not bundled |
| `code-parse` | tree-sitter parsing: `code_parse_outline`, `code_parse_errors` (exact ranges), `code_parse_locate` (definition + uses) for Python, JS/JSX, TS, TSX, Rust, C | desktop, mobile | Built in; native, no permissions (`plugins/native/code_parse.rs`) |
| `demo`, `figure` | Interactive demo jobs / exact SVG figure jobs | desktop, mobile | Not plugins in the current plan: Builder-role jobs (`jobs/demo-builder.md`, `jobs/figure-maker.md`). The brief rules the tutor follows when it requests one are in those files, after `{{brief}}` |

The practice fragment of each native is written for the coach (`coach/base.md`) and reaches it for the problems of ideas taught with that plugin (`docs/plugins.md` §12).

**Web search: standard or plugin?** Verifying a fact (`research_request`) is standard everywhere, and returns a short cited brief. Searching *inside* the lesson (`live-search`) is a plugin, for subjects that need to show current or visual material throughout: fashion, current threats, fast-moving tools.

## What a learner message carries

Besides the learner's words, the tutor can receive three kinds of app-written lines, all in the same user message:

- **Attachments.** Images arrive as image blocks after the message text. When the model can't see images (catalog says no vision) or the file is unreadable, the image becomes the line `[image attached] <name> (not sent to this model)`. Files and folders arrive as one line each, in a text block after the message text: `[attached file] <path>, <n> KiB — read it with file_read or file_find` (`<n> B` under 1 KiB; `[attached folder] <path> — …` with no size). The "— read it with …" hint is added only for agents that have the file tools (tutor, planner, coach; Practice takes images, files and folders on a submission). `<path>` is `~/…` under home, relative to the workspace for a file inside it, and absolute elsewhere. Every message has text; an attachments-only message from an older build replays as just its images and lines. An image path is a repo path, not a document to read.
- **Pictures of a finished section.** An image the learner attached, or a sketch sent with an answer, is sent with every request until the section it was sent in is done (`section_done`; the section is the one the last `phase` op named). From then on it replays as text, `[image attached] <name> (from a finished section, not sent again)` or `[sketch drawn with the learner's <reasoning|answer>] (from a finished section, not sent again)`, for the tutor and the planner alike: a picture costs its area in tokens on every request (a full scratch-pad board about 1,500 on Claude) and the tutor has read it by then. Pictures from before the first section (measuring) and from a section still open are sent; Practice has no sections, so the coach always gets them. Nothing is deleted: the file stays in `attachments/` and the learner's timeline shows it. Tools never put an image before the model: a plugin's figure reaches it as the tool's text result.
- **View state.** When the learner interacted with an interactive figure since their last message, the latest summary per artifact (one line, ≤ 500 characters) is added after the message text and a blank line, one line per artifact sorted by id: `[view state <artifactId>] <summary>`. It is added only in the request; the stored message is what the learner typed.
- **Mentions** are just path references; a `@` mention produces the same line as a picked file or folder (and a mentioned or picked image file is sent as an image).
- **Linked libraries.** A library chosen with "+" on Home is a `{ kind: "library", path: <id>, name }` attachment on the first message, and reaches the model as `` [linked library] <name> (`<id>`) — search it with library_search, read it with library_read `` (the hint only for agents with the library tools). It is a link to synced text, not a folder grant.

The learner's attachments are readable through `file_find` / `file_read`: home, the attached workspace and every granted path are roots. Nothing else is.

## Writing rules for these files

- **Explain why, not only what.** A model that understands the reason follows the method in cases the rules don't cover. Each phase and mode states its reason.
- **Show the target output.** Every live-agent file has at least one example of what the learner actually sees, and a bad version where the failure is common.
- **Our own words.** LearnHarness is AGPL-3.0; no text is copied from it.
- **Exact names.** Tool and field names must match the tool schemas exactly.
- **One fragment per concern.** Don't repeat shared fragments inside agent files.
- **Overrides.** A learner file at `<repo>/prompts/<same relative path>` replaces the bundled file.
- **Word budgets.** Each file has a ceiling (whitespace-split words, `wc -w`, placeholders and flag blocks included). The ceilings are the sizes after the outputs/plugins build of 2026-11-06; a change that would pass one cuts words elsewhere in the same file or raises the ceiling here with its reason. Plugin fragments have their own 250-word cap (above).

| File | Ceiling | File | Ceiling |
|---|---|---|---|
| `shared/voice.md` | 170 | `tutor/base.md` | 1450 |
| `shared/writing.md` | 600 | | |
| `shared/accuracy.md` | 174 | `tutor/phases/measure.md` | 2210 |
| `shared/learner-signals.md` | 406 | `tutor/phases/teach.md` | 2335 |
| `shared/questions.md` | 1465 | `tutor/hunt.md` | 710 |
| `shared/formatting.md` | 225 | `tutor/modes/argument.md` | 595 |
| `shared/learner-files.md` | 228 | `tutor/modes/fact.md` | 378 |
| `shared/workspace.md` | 122 | `tutor/modes/mechanism.md` | 885 |
| `shared/library.md` | 370 | | |
| `shared/writing-style.md` | 130 | | |
| `planner/base.md` | 2680 | `tutor/modes/perceptual.md` | 475 |
| `planner/exam.md` | 510 | `tutor/modes/procedure.md` | 530 |
| `coach/base.md` | 2455 | | |
| `compaction.md` | 288 | `jobs/researcher.md` | 1470 |
| `jobs/graph-builder.md` | 1980 | `jobs/topic-splitter.md` | 198 |
| `jobs/problem-checker.md` | 244 | `jobs/demo-builder.md` | 367 (302 + the moved demo brief rules) |
| `jobs/figure-maker.md` | 252 (210 + the moved figure brief rules) | | |

Raised on 2026-11-07 for the learning-system blocks: `planner/base.md` (the `plan_ask` run-end rule, unmeasured strands), `tutor/phases/teach.md` (verbatim calibration, the field-guide breakdown), `tutor/hunt.md` (exact `lookAt` kinds), `jobs/researcher.md` (ask vs discussion venues).

Raised on 2026-11-10 for answer feedback placement: `shared/voice.md` (address the learner, don't echo the screen), `shared/questions.md` (the prompt holds only the question; the `---` separator; the private verdict note), `tutor/phases/teach.md` (when a step opens with a prediction). Same day, `jobs/graph-builder.md` (already 1542 against 1070; now what is not a source of claims, and field-named topics).

Raised on 2026-11-11 for graph access before planning: `tutor/phases/measure.md` (search the graph before probing, don't re-probe held nodes), `planner/base.md` (held prerequisites from the graph, reuse its ids and titles).

Raised on 2026-11-11 for branch sessions (architecture §4.26): `planner/base.md` (when to split into tracks, the tracks example, the branch-only revision rule), `tutor/phases/teach.md` (the `branch` block: own track only, revision sections, the hand-off close).

Raised on 2026-11-11 for learner comments: `tutor/base.md` (a comment or set-aside question comes first; `preference_add` makes how-to-teach instructions standing orders).

Added on 2026-11-11 for reference libraries (architecture §4.27): `shared/library.md` at 250 (239 today; the libraries list itself is generated and not counted).

Raised on 2026-11-14 for exam mode (architecture §4.14): `planner/exam.md` 351 → 510 (how to weight nodes for the app's daily ranking, `practiceOnly` as a starting call, papers are not sections), `coach/base.md` 1676 → 1940 (the exam format: `marks`, the mark scheme as `rubric`, `marksAwarded`, marking by the library's scheme).

Raised on 2026-11-14 for Practice attachments: `coach/base.md` 1940 → 2050 (the Attachments section: images and files are part of the submission, the same rations apply, read what you can, say what you can't).

Raised on 2026-11-14 for the question gates: `shared/questions.md` 733 → 810 (grade before asking again, never the same question twice, a prediction carries no level).

Raised on 2026-11-15 for the delivery channel: `tutor/base.md` 1277 → 1365 (the `message_send` block: when reply text may not be shown, and what to do).

Raised on 2026-11-15 for install offers: `tutor/phases/measure.md` 1655 → 1840 (when a probe needs a tool: `plugin_request`, `plugin_search`, the learner decides), `tutor/phases/teach.md` 1969 → 2025 (a plugin the device can't run yet is offered to the learner), `planner/base.md` 2403 → 2490 (built-ins waiting for permission can be planned; the learner is asked again when the section starts).

Raised on 2026-11-16 for explanations in standard English prose, after two real sessions (probe feedback as dense paragraphs with drifting pronouns; a probe whose prompt corrected itself mid-sentence and described a circuit in words with the circuit plugin installed): added `shared/writing.md` at 600 (clearer sentences at the same depth: a stated subject, repeat the noun, one name per thing, no note form; prose rather than bullets or numbered steps; a before/after pair), composed for the tutor and the coach; `shared/voice.md` 150 → 170 (cutting filler is not cutting clarity); `shared/formatting.md` 216 → 225 (explanation stays in paragraphs); `shared/questions.md` 810 → 1050 (every field is final copy, show a figure instead of describing it, `explanation` is learner-facing); `tutor/base.md` 1365 → 1450 (working vocabulary stays out of learner text); `tutor/phases/measure.md` 1840 → 1955 (the installed-plugin catalog, what to write after a probe answer); `tutor/phases/teach.md` 2025 → 2040 (the cycle example in full sentences); `tutor/modes/mechanism.md` 460 → 835 (already 806 since the checkable-steps rewrite; now the derived example as paragraphs).

Added on 2026-11-16 for the learner's own writing instructions: `shared/writing-style.md` at 130 (the learner's text is not counted).

Raised on 2026-11-24 after the review of the teaching research (`docs/learning-system.md` §13): `tutor/phases/teach.md` 2040 → 2330 (the exit check is a delayed re-check; how to teach `analyze` and `design`: model one, share one, solo; criteria and two anchors for open checks), `shared/questions.md` 1050 → 1080 (an `explain` check that asks for the learner's own example), `tutor/modes/mechanism.md` 835 → 885 (two cases side by side before the rule), `tutor/modes/procedure.md` 483 → 530 (named subgoals in the worked example), `tutor/modes/perceptual.md` 370 → 475 (mark the deciding feature on the picture; interleave what can be confused), `tutor/modes/argument.md` 463 → 595 (the learner writes the objection and the reply first; argue it out; source a document before weighing it; criteria in the prompt), `coach/base.md` 2050 → 2085 (two anchors with a design rubric).

Same day, after the runs showed the prompt rule alone was not enough (`docs/learning-system.md` §13.8): `shared/questions.md` 1080 → 1130 (settle the question in `working` before writing any other field; the app refuses a false start in what the learner reads or what the answer is graded against; a computed answer gets a `check` script), `tutor/phases/teach.md` 2330 → 2335 (the section header carries the exit re-check's state).

Raised on 2026-12-06 for YouTube (`docs/learning-system.md` §15): `jobs/researcher.md` 1021 → 1265 (`video_search`; a video is read before it is listed; videos as `reference` venues with the minutes to watch; quoting by time), `tutor/hunt.md` 690 → 710 (a listed video goes on the hunt card under its name), `shared/library.md` 250 → 370 (a library made from a playlist is a course on video: lecture order, the lecturer's notation, citing by time, watching is not evidence), `jobs/graph-builder.md` 1902 → 1980 (1963 before this change; a video venue keeps its name and link).

Raised the same day for having a video watched (`docs/video.md`): `tutor/base.md` 1450 → 1680 and `jobs/researcher.md` 1265 → 1470, each for one block behind the `video` flag (what the tool is for, captions first, `visualNeed`, the notes are a model's description). Without a TwelveLabs key neither block is composed.

Changed on 2026-12-07 when video watching moved from "measure and teach" to "measure and plan" (`docs/video.md` §1; measured with `wc -w`): the tutor's block left `tutor/base.md`, whose ceiling returns to 1450 (1447 today), for `tutor/phases/measure.md` 1955 → 2210 (2205 today, 1951 before; the block gained one sentence saying it is there to understand what the learner wants to learn), so no teaching prompt can carry it; `planner/base.md` 2490 → 2680 (2677 today, 2487 before) for the planner's own block. All behind the `video` flag.

Raised on 2026-12-06 for the question formats (`docs/learning-system.md` §16; measured with `wc -w`): `shared/questions.md` 1130 → 1465 (1452 today, 1130 before; of the 322 added words, 241 are the "When the answer is a picture" block behind the `draw` flag, composed only where a drawing can be drawn and seen, and the rest is the `multi` format, always composed; the clause that allowed multiple choice for "short reviews on a phone" is removed, because that review is now the coach's card deck), `coach/base.md` 2085 → 2455 (2452 today, 2084 before; of the 368 added words, 178 are behind `draw` (the **Draw** type and its two schema lines) and 189 behind `cards` (the card deck under "Formats"); `draw` is set only in a one-at-a-time session and `cards` only in a deck, so no session composes both).
