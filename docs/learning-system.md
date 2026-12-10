# Learning system: target levels, starting point, plan controls, hunts, field guide, calibration

Status: **built 2026-11-07.** Written 2026-11-06 as the design; the code now exists in `crates/harness` (records, ops, tools, gates), `crates/harness/prompts` (each feature behind a template flag, all on) and `ui/`. This document is still the source of truth for behaviour. §10 records the closing review and what remains open. §13 records the review against the research of 2026-11-24 and what it changed: how `analyze` and `design` are taught, the delayed re-check, the mode prompts, the first practice after teaching with phone reminders, and marked images. §14 (2026-12-04) records follow-up predictions: at depth `deep`, a prediction that falls short is asked again before the step is taught.

## 0. Scope: learning system, not technical architecture

Everything here changes **how the harness teaches**:
- what the agents are told to do;
- what the goal and plan contain;
- what the learner model records;
- what the learner can control.

**Nothing here changes the technical architecture** (`docs/architecture.md` §6):
- the stack (Rust core, Tauri, plain ES-module UI);
- the agent runtime, op-log storage and replay;
- the model roles;
- sync (still not built);
- the plugin system (built separately since this was written; no catalogue plugin is part of this work).

The implementation does touch code, but only by **extending existing mechanisms**:
- new fields on existing records (`goal`, `plan` sections, `question_ask`, `probe_done`, scope brief);
- a few new tools and session ops, of the same shape as today's;
- extra gate conditions in the existing phase machine;
- UI controls on existing surfaces (plan card, flow, Map, close).

No new subsystem, process, store or dependency is introduced.

**Priority.** Learning outcomes decide the features. The UI's job is to make them usable and remove everything else ("Carrel", `docs/ui-design.md`). Where `ui-design.md` conflicts with a feature here, `ui-design.md` is revised; it doesn't veto the feature.

### Feature flags

The prompts are live, so every prompt instruction that depends on unbuilt code sits inside a template flag block (`{{#flag}} … {{/flag}}`). The composer drops a block whose flag isn't set (`crates/harness/src/prompts.rs::render`), so today's app is unaffected. Turn a flag on in the same change that builds its code.

| Flag | Feature | Prompt files with blocks |
|---|---|---|
| `levels` | §2 Target levels | `tutor/phases/measure.md`, `tutor/phases/teach.md`, `planner/base.md`, `planner/exam.md`, `shared/questions.md` |
| `starting_point` | §3 Starting point | `tutor/phases/measure.md` |
| `plan_controls` | §4 Plan controls (incl. known sections) | `planner/base.md`, `tutor/phases/teach.md` |
| `hunts` | §5 Hunts, debrief, heuristics, frontier | `tutor/base.md`, `tutor/phases/measure.md`, `tutor/phases/teach.md` (+ the whole `tutor/hunt.md`), `planner/base.md` |
| `field_guide` | §6 Field guide | `jobs/researcher.md`, `tutor/phases/teach.md` |
| `calibration` | §7 Calibration feedback | `shared/learner-signals.md`, `tutor/phases/teach.md` |
| `known_section` | §4, per compose: set only when `plan_controls` is on and the current section has `assumedKnown: true` | `tutor/phases/teach.md` |
| `hunt_active` | §5, per compose: set only when `hunts` is on and the current section's hunt is enabled and not skipped | `tutor/phases/teach.md` |
| `predict_again` | §14, per compose: set only when the plan's depth is `deep` | `tutor/phases/teach.md` |

Purpose `course` is introduced together with `levels`: the `goal_set` schema's `purpose` enum gains `"course"` in that change.

`coach/base.md` is live (2026-11-14) and written for the target without flags; the coach's state block sets the `calibration` flag when the block exists.

---

## 1. Principles behind all six features

1. **The learner owns *what* and *how far*; the system owns *how*.** Learners know their goals, interest, time and how deep they want to go. They're poor judges of learning methods: people rate massed study as more effective even after their own test showed the opposite (Kornell & Bjork 2008), and restudying raises confidence more than testing while teaching less (Roediger & Karpicke 2006). Handing learners full control of their trajectory is one of the legends Kirschner & van Merriënboer (2013) review. So the learner gets controls over scope, depth, exploration and pace. Ordering, roots, teaching mode and checks stay with the planner and tutor, and the learner's choices are applied *through* them, never around them.
2. **Choice motivates.** Offering choices increases intrinsic motivation, effort and task performance (Patall, Cooper & Robinson 2008). The same meta-analysis found the effect on motivation *largest* for choices that don't bear on instruction, so the controls here are justified by what the learner knows (their goal, time and interest), not by a claim that weightier choices motivate more. Defaults matter too: anything preselected tends to be accepted, so learning-relevant options are never preselected against the learner's interest.
3. **Evidence over feeling, everywhere.** Feeling that you understand isn't evidence of understanding (Deslauriers et al. 2019; Rozenblit & Keil 2002). Searching the web inflates people's estimate of their own knowledge (Fisher, Goddu & Keil 2015). Overconfident learners stop studying too early and retain less (Dunlosky & Rawson 2012). So:
   - only a passed check closes a section;
   - nothing the learner reads, finds or says about themselves counts as evidence until it's checked;
   - the learner is shown how well their confidence matches their results.

---

## 2. Target levels

### What
Every section of a plan has a **target level**: how far the learner should get with that material. There are four levels, in plain words:

| Level | Covers (revised Bloom) | What the learner can do | Example check (voltage divider) |
|---|---|---|---|
| **Explain** | remember + understand | State it and say why it holds | "Why is the current the same through both resistors?" |
| **Use** | apply | Apply it to a new case | "Find $R_1$ given 3 V across 1 kΩ on a 12 V supply." |
| **Analyze** | analyze + evaluate | Take a situation apart, diagnose it, judge between options | "This divider reads 2.1 V instead of 3 V once the load is attached. Why?" |
| **Design** | create | Build something new that meets constraints | "Choose resistors that give 3.3 V from 5 V and stay within 5% when driving a 10 kΩ load." |

### Why
- **The levels are a vocabulary for "how far",** which the goal and plan lacked. "Understand transformers" can mean explaining attention or building a model. Without a target, the tutor over-teaches some learners (e.g. design tasks for someone who needs analysis for a course) and under-teaches others.
- **They come from the revised Bloom taxonomy** (Krathwohl 2002), which crosses six cognitive processes with four kinds of knowledge. The four kinds map onto our node kinds (`fact` ≈ factual, `mechanism` ≈ conceptual, `procedure` ≈ procedural); metacognitive knowledge is §7.
- **Four levels, not six.** Remember and understand are merged because the method never teaches recall without understanding. Analyze and evaluate are merged because, in practice, the checks look alike. Fewer levels can be assigned more consistently **[inference]**, and the learner can read them without a glossary.
- **Not a ladder to climb from the bottom.** Practicing higher-order questions improves higher-order performance, while fact quizzes alone do not (Agarwal 2019). So the probe keeps opening high, and the tutor doesn't drill lower levels first "to build up".
- **A level is not a difficulty.** A Use question can be harder than an Analyze one, and question writers also weigh time, difficulty and the learner's experience (Lemons & Lemons 2013). The level is what kind of thing the check demands; difficulty is tuned separately.

### Where levels live (and where they don't)
- **Not in the knowledge graph.** Nodes and edges are claims and dependencies; a level describes *the learner's hold on* a node. "Build a transformer" is its own `procedure` node with `requires` edges to the concepts it uses. It is not a deeper copy of "explain transformers", and there is no "explain → build" edge.
- **Goal record:** `depth: "pass" | "solid" | "deep"`, which sets the default target levels.
- **Plan section:** `targetLevel`.
- **Checks and probe questions:** `level`, the level the question was written to demand. Writing a question *to* a level is easier and more consistent than classifying an existing question afterwards **[inference]**.
- **Learner model (derived, never stored):** per node, the highest level with a passing check, plus the check ids that show it.
- **Probe map:** per strand, `levelReached`.

### Behavior
**Planner:**
- sets `targetLevel` per section, from `depth`, the goal's `successLooksLike`, and the learner's controls (§4);
- writes the section's `exit` at that level.

Depth defaults:

| Depth | Default target | Typical use |
|---|---|---|
| `pass` | Use; Explain for background-only sections | Course or exam the learner just wants done; exam papers override (below) |
| `solid` | Use, and Analyze for the sections the goal centres on | Most goals |
| `deep` | Analyze, and Design where the field has a natural design task | Curiosity and project goals |

In exam mode the target per section comes from the past papers: the highest level the papers actually ask for on those nodes.

**Tutor:**
- writes every check with `level` set;
- uses checks at lower levels freely while teaching, but makes sure the exit is shown **at the target level**;
- teaches `analyze` and `design` as skills, whatever the section's mode: one modelled case, one shared case, one solo case (§13.1).

**Gate** (code): `section_done` requires all of
1. every node in the section has a passing check (unchanged);
2. at least one passing check in the section at `level ≥ targetLevel`;
3. one such check is a **delayed re-check**: its node has an earlier answered check and, in a section of several nodes, at least one other question was answered between the two (§13.2). A known section (§4) and a merge's revision section are exempt.

**Probe:** brackets record the level reached, e.g. "uses the divider rule; can't analyze a loaded divider." The planner uses this to decide where to start each strand *and* how far each section must go.

**Coach** (built 2026-11-14): the scheduler targets each node's gap between the level reached (`NodeState.level_reached`, from graded answers that carry `level`) and the plan's target level, one step at a time and never above the target; `problem_commit` refuses a problem at any other level. It adds two problem types:
- **Critique** (Analyze): find the flaw in a given solution, design or argument.
- **Design to constraints** (Design): graded against a rubric committed beforehand.

**Map:** the level appears as text in the detail line ("Reached: Use · Aim: Analyze"), not as an extra box state. The three box states stay readable at a glance.

### Alternatives considered
| Alternative | For | Against |
|---|---|---|
| No levels (today) | Simple | Depth is implicit; over- and under-teaching are invisible |
| Bloom's six levels | Standard | Distinctions the learner can't use and checks can't consistently hit |
| Levels as graph structure (nodes per level, "explain → build" edges) | Visible in the graph | Wrong model: levels describe the learner, not the knowledge; duplicates every node |
| SOLO taxonomy (Biggs) | Describes structural complexity of answers | Better for grading essays than for setting targets; another vocabulary for the learner |
| Mastery percentage per node | One number | Hides *what* the learner can do; conflates forgetting with never-learned |
| **Four plain levels as section targets, learner-model evidence and check tags** (chosen) | Says "how far" in words the learner understands; gates on real evidence | Level tags are the tutor's judgement **[inference: reliable enough at four levels]** |

### Acceptance criteria
- `goal_set` accepts `depth`; `plan_write` sections carry `targetLevel`; `question_ask` (probe, check) carries `level`; `probe_done` strands carry `levelReached`.
- `section_done` is refused when no passing check in the section is at or above `targetLevel`, and the error says which level is missing.
- The learner model reports, per node, the highest passed level and its evidence, computed from ops.
- The Map detail line shows reached and aimed levels.
- No graph node or edge stores a level.

---

## 3. Starting point

### What
At goal time the learner chooses how they're measured:

| Option | Behavior |
|---|---|
| **Measure me** (default) | The full probe: 2–4 questions per strand, 8–15 in total |
| **Quick check** | 3–5 questions in total, on the strands that most change the plan |
| **I'm new to this** | No probe questions. Every strand is recorded as `unprobed` with the reason `new`. The plan starts from the field's foundations, and the first check of each section doubles as measurement |

The choice is remembered as the learner's default in device settings (`startingPoint`) and can be changed in Settings or when it's asked.

### Why
- **Probing is valuable,** and not just for planning: attempting to answer before instruction improves later learning even when the attempt fails (the pretesting effect: Richland, Kornell & Kao 2009; prequestions: Pan & Carpenter 2023). So "Measure me" stays the default.
- **For a complete beginner, the probe's planning value is close to zero.** Every strand bottoms out, and a run of "I don't know" answers is discouraging. A LearnHarness user publicly complained about exactly this, because he always learns topics from scratch.
- **"I'm new to this" doesn't skip measurement; it moves it.** The first check of each section shows whether the learner was really new to that part. If the learner breezes through, the tutor sends the planner an `ahead` request with the evidence, and the plan shrinks.
- **Asking "Have you studied any of this before?" is allowed.** It asks for a fact about the learner's history, not a rating of their skill, so it doesn't break the rule against self-assessment. The tutor may use it to suggest a starting point, but the learner chooses.

### Behavior
- `goal_set` gains `startingPoint: "measure" | "quick" | "new"`.
- With `new`, `probe_done` may be called with zero questions. It still waits for the scope brief, because the planner needs it.
- With `quick`, the tutor prioritises strands where a wrong guess would change the plan most (e.g. a strand that decides whether a foundation section is needed).
- The planner treats `unprobed: new` strands as starting from their roots, and says so in `approach`.

### Alternatives considered
| Alternative | For | Against |
|---|---|---|
| Always probe (today) | Best plan | Wastes beginners' time; the reported complaint |
| Never probe | Fast | Re-teaches what experienced learners hold; misses misconceptions |
| Infer the starting point automatically from the learner model | No question | No data for new topics, which is exactly the case in question |
| **Learner-chosen, remembered default, measurement moved into teaching for "new"** (chosen) | Fits both kinds of learner; nothing lost for "new" | One more question at goal time (skipped when the default is set) |

### Acceptance criteria
- With `startingPoint: "new"`, no `question_ask role:"probe"` is issued, and `probe_done` succeeds once the brief has arrived.
- With `quick`, the tutor asks at most five probe questions; the count is visible in the ops.
- The default persists in `settings.json`.
- In `new` mode, a fast pass of a section's first check by a wide margin leads to an `ahead` `plan_change_request` that cites the evidence.

---

## 4. Plan controls

### What
The plan card gets real controls. They're hidden by default: a **"⋯" menu** on the plan title and a "⋯" on each section open them.

**Whole plan (⋯ on the title):**
- **Depth:** Just pass / Solid / Deep (§2).
- **Explore:** Off / Suggest / On (§5).
- **Sitting length** (minutes).
- **Style:** "Let me reason it out" / "Explain it to me", the default for sections.

**Each section (⋯ on the section):**
- **How far:** Explain / Use / Analyze / Design.
- **Include:** Keep / Don't need this.
- **"Parts I already know…"**: a short free-text comment, e.g. "I already know KVL, just not loaded dividers."
- **Tools:** checkboxes, as today.
- **Hunt:** a toggle, shown only when the planner marked a hunt available (§5).
- **Note for the planner**: free text.

**Visible without opening anything:**
- the plan itself, as today;
- a short line under each edited section ("Analyze only", "Hunt on", "You know part of this");
- greyed known sections.

**Sending:**
- edits collect locally while the learner edits;
- the one primary button becomes **"Send changes"**, with an optional comment, plus "Discard";
- **Approve** is available only when no edits are pending.

### Why
- Planning from a chat prompt alone (LearnHarness) leaves the learner guessing what can be changed and how to say it. Structured controls name the choices that actually change a plan, and the free-text note covers the rest.
- The split follows principle 1: the controls cover what the learner knows best (scope, depth, time, interest). The planner keeps prerequisites and teaching method, and reconciles the learner's edits with them.
- Hiding the controls behind "⋯" keeps the plan readable at a glance (`docs/ui-design.md` §2.3, extraneous load) while leaving the controls one click away.

### How the planner handles edits
All edits go to the planner as one structured diff (`planEdit` op) plus the learner's comment. The planner:
- **"Don't need this":** removes the section. If a later section depends on it, it either keeps a minimal bridge inside the dependent section's notes or explains on the card why the section is needed. The learner can insist.
- **"Parts I already know…":** **splits the section into two**:
  - a **known section**, `assumedKnown: true`, holding the nodes the learner says they know, shown greyed with "You said you know this";
  - the remaining section, taught normally.

  If the comment covers the whole section, the whole section becomes known.
- **How far:** sets `targetLevel` and rewrites the `exit` to match. If the level conflicts with the goal (e.g. Explain on a section whose node is "design a filter"), it warns on the card in one sentence but applies the learner's choice.
- **Depth, style, sitting length:** re-derives section defaults that the learner hasn't set explicitly; never overrides an explicit section setting.
- **Explore:** see §5. Turning it off removes all hunt toggles.
- **Unclear request:** it may ask **one question on the card** with `plan_ask { question, options[] }` (a choice with an "other" field), then wait for the answer. This is the planner's only direct line to the learner. It keeps the planner a planner, not a second tutor.

Re-approval rules don't change: removing sections or changing the goal needs approval; other changes apply with a notice. The same controls are available on the plan sheet during teaching; those edits go through the existing background planner job.

### Known sections, during teaching
When teaching reaches an `assumedKnown` section, the tutor:
1. asks **one** check, at the section's target level, tagged to the hardest node in the section;
2. **pass:** `section_done`. The gate for known sections is one passing check in the section at `≥ targetLevel`;
3. **miss:** code records `knownRefuted` (the section loses `assumedKnown`, un-greys, and the normal per-node gate applies), and the tutor teaches the section right there. No trip to the planner is needed, because the section is already in the plan.

**Why verify instead of trusting.** "I already know this" is a self-assessment, and self-assessments are unreliable, especially for overconfident learners (Dunlosky & Rawson 2012). One check costs about a minute; building on a false foundation costs the rest of the session.

### Alternatives considered
| Alternative | For | Against |
|---|---|---|
| Chat-only plan changes (LearnHarness, and today's "Suggest a change") | Flexible | The learner doesn't know what's changeable; ambiguous requests |
| Learner edits the plan directly (drag sections, edit nodes) | Full control | Breaks prerequisites; the learner owns method decisions they're poor at |
| Controls always visible | Discoverable | Clutters the plan for the majority who approve as-is |
| Trust "I already know this" | Fast | Builds on unchecked self-reports |
| Send the learner back to the planner when a known section fails its check | Planner sees everything | A round trip for something the plan already contains |
| **Hidden "⋯" controls, diff to the planner, split-and-verify known parts** (chosen) | Learner sets what and how far; planner keeps the route coherent; nothing unverified is built on | More planner calls when learners edit |

### Acceptance criteria
- The plan card shows "⋯" on the plan and on each section; the controls are hidden until opened.
- Edits are batched; "Send changes" writes one `planEdit` op and starts one planner job.
- A "parts I already know" comment yields two sections, one with `assumedKnown: true`, rendered greyed.
- A known section closes on one passing check at its target level; a miss writes `knownRefuted` and switches to the normal gate without a planner job.
- The planner can call `plan_ask`; the question renders on the card, and the answer resumes the planner.
- Approve is disabled while edits are pending.

---

## 5. Hunts and debriefs

### What
Before a section is taught, the learner may go on a **hunt**: an assignment to find things out for themselves, using the web, forums, videos, papers, people. They come back when they like, and the tutor **debriefs** what they found before teaching the section.

### Why
- **Exploring before being taught deepens understanding when instruction follows.** Learners who first explore contrasting cases or attempt a problem, and are then taught, understand concepts better than those taught first (Schwartz & Bransford 1998; Schwartz & Martin 2004). A meta-analysis of 53 studies puts problem solving before instruction ahead of the reverse order (g = 0.36), more so when done with fidelity to productive failure, but *behind* it for learners in grades 2–5 and for domain-general skills (Sinha & Kapur 2021). The gain shows in conceptual understanding and transfer, not in procedural skill (Kapur 2014). It appears only when the task uses contrasting cases or the instruction builds on the learner's own attempts (Loibl, Roll & Rummel 2017), and the explanation lands better because the learner arrives knowing what they're missing.
- **Curiosity improves memory,** including for material met while curious (Gruber, Gelman & Ranganath 2014). Searching to learn is its own studied activity (Vakkari 2016).
- **Knowing a field includes knowing its people and places.** Expertise grows partly through taking part in a community of practice: its norms, its folk knowledge, who to ask (Lave & Wenger 1991). A tutor alone can't give a learner that.
- **Breadth.** A hunt surfaces perspectives, applications and adjacent topics that a minimal route deliberately skips.

**But unguided discovery loses to explicit instruction.** *Guided* discovery, with a clear question, scaffolding and feedback afterwards, beats both (Alfieri et al. 2011; Kirschner, Sweller & Clark 2006 on minimal guidance). And searching inflates how much people think they know (Fisher, Goddu & Keil 2015). So:
- a hunt always has a **question**, never just a topic;
- it is always followed by a **debrief that corrects**;
- it **never counts as evidence**.

### When a hunt can happen
**Never decided by the system alone:**
- **Explore setting** (goal record; editable on the plan card): `off` / `suggest` / `on`.
  - `off` is the default, and isn't asked about, for `purpose: "course" | "exam"`. Those goals never get hunts at all: `goal_set` forces explore `off`, and `plan_write` refuses a section that marks a hunt available whatever `explore` the plan itself declares (the refusal names the purpose).
  - For curiosity, project and work goals, the tutor asks once at goal time.
  - `on` only means available hunts are shown expanded on the plan card. It never enables one.
- **The planner may mark a section `hunt.available`,** with a one-line `reason`, only when **all four** hold:
  1. Explore is `suggest` or `on`.
  2. **The material isn't fully settled:** the strand has practitioner lore, a live debate, several competing explanations, or real applications the learner hasn't met. Settled introductory content (e.g. most of calculus 1) fails this test, and hunts there add little.
  3. **Readable sources exist:** at least one venue whose entry level the learner meets now (§6). A calculus 1 learner can't usefully read research mathematics; a learner who has done op-amp basics can read the EEVblog forum.
  4. **Time allows:** no hunts when the deadline is close.
- **Only the learner enables a hunt** (toggle on the plan card or the plan sheet). Code rejects `plan_write` setting `hunt.enabled`.
- **Always skippable,** before or during, at no cost. The section simply starts with normal teaching.

### The hunt card
At the start of a section with an enabled hunt, the tutor calls `hunt_send`:
```
hunt_send { sectionId,
  question,                        // a question to answer, never a topic
  lookAt: [{ kind, venue?, why }], // kinds: forum thread, datasheet, lecture, hobbyist video, paper, docs, person to ask
  bringBack: [string] }            // what to return with
```
- Good question: "Find out why op-amp circuits almost always use negative feedback, and where people disagree about it."
- Bad question: "Learn about op-amps."
- `bringBack` is always:
  - claims (with sources if they have them);
  - open questions;
  - anything surprising;
  - practical tips.

The learner sees the card in the flow. It offers a return form (notes, links, files), **"I'm back"**, and **"Skip hunt"**. There's no deadline; the session waits, and the learner can still message the tutor meanwhile. Once teaching has left the hunt's section the card stays in the flow as history, showing its own finished state and no form: a hunt is driven only while its section is the current one.

### What the learner brings back
**Anything:** notes, links, files, half-remembered tips, claims with or without sources. Requiring sources would filter out exactly the knowledge the learner actually picked up, and learners don't remember which thread a trick came from.
- A **claim without a source** is judged on its content.
- A **claim with a source:** the researcher reads the source. If the claim and source disagree, the tutor treats it as a probable slip or misremembering and asks, rather than marking the claim wrong.
- **Unreadable attachments** (PDFs and images, until page reading exists) are passed to the tutor as "unread attachment; the learner says it's about X".

### The debrief
Before teaching the section, the tutor:
1. reads everything brought back, sending linked pages to the researcher;
2. sorts each claim into **correct**, **partly correct**, **wrong**, **practitioner tip**, or **interesting but off-route**, and records the sort with `debrief_record`;
3. names wrong and partly correct claims plainly, because searching inflates the feeling of knowing;
4. teaches the section using the learner's findings as reference points: "the forum post you found says X; here's why that's right in this case and wrong in that one";
5. parks off-route items with `frontier_park`.

`section_done` never counts anything from a hunt; the exit still needs passing checks after the debrief.

### Practitioner tips: the `heuristic` node kind
Tips like "put a 100 nF capacitor next to every IC's power pin" are useful, true *enough*, and not derivable in the lesson. They become graph nodes of kind **`heuristic`**, with:
- `attribution`: who says it (a community, a source);
- `scope`: when it applies, and when it doesn't;
- the label "rule of thumb, not a law" whenever the tutor presents it.

`heuristic` is a graph kind, **not a teaching mode**. Heuristics are taught inside the surrounding section's mode, with the label. A tip the debrief finds wrong is recorded as a misconception, not a node.

### Frontier list
Off-route topics from hunts and debriefs go to `frontier.jsonl` in the data repo (append-only, one op per item):
```
{ op: "frontier", opId, at, topic, why, from: { sessionId, huntId? } }
```
A learner can start a new session from any frontier item. This is how hunts open the door to new subjects.

### Alternatives considered
| Alternative | For | Against |
|---|---|---|
| Tutor as the only source (today) | Efficient, verified | No breadth, no community, no self-directed search skill |
| Free exploration, no debrief | Maximum autonomy | Loses to guided instruction; misconceptions and inflated confidence stick |
| Hunts as standard for every section | Maximum breadth | Wasted on settled material and on learners who just want to finish |
| Planner turns hunts on itself | Hunts happen where useful | Takes the decision away from the learner; unwanted detours |
| Sources required for every claim | Easy verification | Filters out what the learner actually learned |
| **Opt-in guided hunts, four-condition eligibility, anything-goes return, mandatory debrief, no exit credit** (chosen) | Breadth and curiosity with correction; learner keeps control | Debrief adds a turn; eligibility is the planner's judgement |

### Acceptance criteria
- `goal_set.explore` defaults to `off` for course and exam goals without asking.
- `plan_write` with `hunt.available` while explore is off, or with `hunt.enabled` at all, is refused; on a course or exam goal it is refused whatever the plan's `explore` says, and the message names the purpose.
- `hunt_send` is refused unless the current section's hunt is enabled.
- Every hunt keeps its own state: a card in an earlier section stays finished, and its return or skip is refused.
- "Skip hunt" works before and during a hunt, and teaching starts normally.
- The return form accepts notes, links and files, none required.
- `debrief_record` is required before the first `question_ask` of a hunted section (the gate refuses teaching questions until the debrief is recorded, or the hunt was skipped).
- Hunt and debrief ops never satisfy any part of the `section_done` gate.
- `frontier_park` appends to `frontier.jsonl`; frontier items can start a session.

---

## 6. Field guide

### What
For each strand, the scope brief records:
- **discourse type**: `settled` / `practitioner-lore` / `active-debate`;
- **venues** where the field lives:
```
venues: [{ name, url?, kind: "ask" | "discussion" | "reference",
           entryLevel: string,   // what the learner must hold for it to be useful, e.g. "op-amp basics"
           note }]
```
At session close the learner gets a **field guide**: the venues useful now, and those coming up with what unlocks them (e.g. "EEVblog forum: useful after op-amps").

A video worth watching is listed as a `reference` venue whose name carries the minutes to watch and whose `url` starts there (§15).

### Why
- It answers "where do I ask, and where do people in this field actually talk?", which a tutor alone can't (Lave & Wenger 1991). It also makes hunts possible (§5, condition 3).
- **Asking and reading are different.** A calculus 1 learner can't follow mathematical discussion but *can* ask on Math StackExchange. So `ask` venues are useful at every level, while `discussion` venues unlock as the learner levels up.
- **Purpose-aware.** With `depth: "pass"`, the guide shows only `ask` venues: where to get help, nothing else.

### Where it lives
- **The record** lives on **topics** in the knowledge graph: the builder job submits a `venue` op naming the topic
  whose material the venue serves (`crates/harness/prompts/jobs/graph-builder.md` §6), and the read model aggregates
  each topic's own venues with its descendants'. A second session on the same topic refines the row instead of
  copying it, so the guide grows across sessions (`crates/harness/src/graph/`).
- **The Map** shows it from the graph, not from a session: a closed "Where the field lives" panel lists the topics
  that have venues (row → jump to the topic), and an idea's card lists its topic's own plus descendants' venues
  grouped Ask / Discussion / Reference (`docs/ui-design.md` §7.6, §7.7.6). With no venues in the graph, neither
  renders.
- **The close** remains the session's own judgement: it lists the venues *this session's brief* found, split into
  useful now / later by the rule below (`docs/ui-design.md` §7.7.5).

A venue is "useful now" when its `entryLevel` is covered by what the learner holds. The graph cannot compute that
yet — `entryLevel` is a phrase ("op-amp basics"), not a level id — so the tutor judges the session's brief, and the
Map shows the topic's venues without a now/later split.

### Acceptance criteria
- Scope briefs carry `discourse` per strand and a `venues` list, each venue with a kind and an entry level.
- The Map shows the guide per **topic** (own plus descendants' venues), and the close lists the session's venues useful now and those coming up; with `depth: "pass"`, only `ask` venues are listed.

---

## 7. Calibration feedback

### What
From the confidence the learner already gives on every answer, show them how well their confidence matches their results, in the same words as the confidence buttons:

> When you picked *Fairly sure*, you were right 9 of 15 times.

### Why
- Knowing what you know is the metacognitive part of the revised Bloom taxonomy (Krathwohl 2002), and it matters: overconfident learners end study too early and retain less (Dunlosky & Rawson 2012).
- The data already exists. `question_ask` answers carry confidence in five buckets (10/30/50/70/90, `docs/ui-design.md` §7.2.4) plus a verdict.

### Behavior
- **Computed by code** from ops: per plan (per topic once per-topic calibration is built — it is not yet), per confidence bucket, the share of correct answers. **Every graded probe and check answer counts**: a probe answer has no node, and that only keeps it out of the per-node learner model, not out of calibration. A `predict` answer never counts, graded or not: it is an attempt made before the teaching, not a claim to know. An "I don't know" answer carries no confidence, so it never counts.
- **Threshold:** shown only once a plan has **20** graded answers with confidence. Within that, report only buckets with **at least 5** answers.
- **What's said:**
  - name a bucket only when accuracy differs from the bucket's value by **15 percentage points or more**;
  - otherwise, one line saying confidence matches results;
  - always observational, never moralizing.
- **Where:** the close (tutor, from `session_state.calibration`), the Map page's block under the counts, and on request.
- The tutor also uses it while teaching: an overconfident learner gets more checks before sections close; an underconfident one gets told when they were right.

### Acceptance criteria
- `session_state` includes a `calibration` block only when the threshold is met.
- Close text and Map line match the computed numbers.
- No calibration is shown below the thresholds.

---

## 8. Data, tools and gates (summary for implementers)

### Records
| Record | New fields |
|---|---|
| `goal_set` | `purpose` adds `"course"`; `depth: "pass" \| "solid" \| "deep"`; `explore: "off" \| "suggest" \| "on"`; `startingPoint: "measure" \| "quick" \| "new"` |
| `probe_done` strand | `levelReached: "none" \| "explain" \| "use" \| "analyze" \| "design"`; `confidence: "unprobed"` allows `reason: "new" \| "skipped"` |
| `question_ask` | `level: "explain" \| "use" \| "analyze" \| "design"` (required for `probe` and `check`) |
| Plan section | `targetLevel`; `assumedKnown?: boolean`; `knownNote?: string`; `hunt?: { available: boolean, reason, enabled: boolean }`; `learnerNote?: string` |
| Plan (whole) | `depth`, `explore`, `minutesPerSitting`, `style` (mirrors of the learner's controls); optional `tracks: [{ id, title, sectionIds, after }]` for a plan taught as parallel branch sessions that merge (architecture §4.26) |
| Plan section | `revision?: true` on the code-written revision section that starts a merge track (§4.26) |
| Session header | `fork?: { parent, upToAt, upToOpId, trackId }` / `merge?: { origin, parents, upToAt, upToOpId, trackId, completed }` (§4.26) |
| Scope brief | strands gain `discourse`; top-level `venues[]` |
| Graph node `kind` | the graph exists; `heuristic` with `attribution` and `scope` is not built yet; provenance `kind` adds `hunt` (with `unverified: true` until the debrief marks the claim correct) when it is |
| `Outcome` (when practice exists) | `level` |
| Device settings | `startingPoint` default |

### Session ops (new)
| Op | Written when |
|---|---|
| `planEdit { edits, comment }` | The learner sends plan changes |
| `planAsk { question, options }` / `planAnswer { answer }` | The planner asks on the card / the learner answers |
| `knownRefuted { sectionId, questionId }` | A known section's check is missed |
| `huntSend` / `huntReturn { notes, links, files }` / `huntSkip` | Hunt lifecycle |
| `debrief { huntId, claims[] }` | `debrief_record` |
| `branch { track, planVersion, upToAt, upToOpId, children[] }` | A plan with tracks is approved: the origin forked its other root tracks (§4.26) |

The frontier lives in `frontier.jsonl`, not in a session.

### Tools (new)
| Tool | Agent / phase | Arguments |
|---|---|---|
| `plan_ask` | planner | `{ question, options[] }`; pauses the planner until answered |
| `hunt_send` | tutor: teach | see §5 |
| `debrief_record` | tutor: teach | `{ huntId, claims: [{ claim, source?, verdict: "correct" \| "partial" \| "wrong" \| "tip" \| "offroute", note, attribution?, scope? }] }` |
| `frontier_park` | tutor: all phases | `{ topic, why }` |

### Learner commands (new)
| Command | Effect |
|---|---|
| `edit_plan(sessionId, edits, comment)` | `planEdit` op + planner job |
| `answer_plan_question(sessionId, answer)` | `planAnswer` op, resumes the planner |
| `hunt_return(sessionId, huntId, payload)` / `hunt_skip(sessionId, huntId)` | Ops, then wakes the tutor |
| `start_from_frontier(itemId)` | A new Learn session seeded with the item |

### Gates (additions to `docs/architecture.md` §4.10)
1. `section_done`: also needs ≥ 1 passing check in the section at `level ≥ targetLevel`.
2. `section_done` for `assumedKnown` sections: one passing check at `≥ targetLevel` is enough; after `knownRefuted`, rule 1 and the normal per-node rule apply.
3. `probe_done`: zero questions allowed when `startingPoint: "new"`; at most five when `"quick"`. It still needs the brief.
4. `plan_write`: refused if any section sets `hunt.enabled`, or `hunt.available` while explore is `off` — and refused on a `course` or `exam` goal whatever the plan's `explore` says (§5).
5. `hunt_send`: refused unless the current section's hunt is enabled.
6. Teach-phase `question_ask` in a hunted section: refused until a `debrief` op exists for that hunt, or the hunt was skipped.
7. Nothing from a hunt or debrief counts toward any `section_done` condition.
8. `question_ask`: refused while the latest answered probe or check has no verdict (a choice answer and "I don't know" are graded by code; a `predict` needs none), so no answer is lost to the gates, calibration or the learner model.
9. `question_ask`: refused when the learner already answered a question with the same prompt (not in a `perceptual` section or a view task, which repeat one prompt over different examples; a question set aside may be asked again).
10. `goal_set` on an exam goal: `exam.date` is `YYYY-MM-DD` or absent; the planner's days and sittings left are counted from it (one sitting a day).
11. A regrade (`verdict_record` again on the same question) replaces the earlier verdict everywhere: the gates, calibration and the learner model's outcome log.

---

## 9. Files changed by this design

**Prompts** (`crates/harness/prompts/`):
- `tutor/base.md`;
- `tutor/phases/measure.md`;
- `tutor/phases/teach.md`;
- **new** `tutor/hunt.md`;
- `planner/base.md`;
- `planner/exam.md`;
- `jobs/researcher.md`;
- `shared/questions.md`;
- `shared/learner-signals.md`;
- `coach/base.md`;
- `jobs/graph-builder.md`;
- `README.md` (tools, composition, flags).

**Docs:**
- this file;
- `docs/architecture.md` (requirements R14–R17, pointer, vocabulary);
- `docs/ui-design.md` (plan card "⋯" controls, known sections, planner question, hunt card, field guide, Map level and calibration lines, Settings default);
- `docs/agent-system-plan.md` (not-built list).

**Composer wiring:**
- With `hunt_active`, `{{hunt}}` in `teach.md` is the body of `tutor/hunt.md`, rendered with `{{hunt.state}}` (`ready` / `out` / `returned`). Without the flag the block, and its placeholder, are dropped.
- With `known_section`, `{{section.knownNote}}` is the learner's comment. With `levels`, `{{section.targetLevel}}` is shown; with `plan_controls`, `{{section.learnerNote}}` is shown (empty string when the learner left none).
- New `session_state` fields are rendered when their flag is on: depth, explore, starting point, target levels, known sections, the hunt state, venues, calibration.
- **Required test:** compose every agent × phase × mode with all flags off (no error; output equals today's apart from one unflagged wording fix in `teach.md`, where checks are no longer described as hidden behind a button, matching the current UI) and with all flags on (no leftover `{{`, no missing placeholder).

---

## 10. Review checklist (for the verifying agent)

Check each item against code and ops, not against UI screenshots alone.

**Closing review, 2026-11-07.** Every box below was checked against the code and the op logs
(unit tests, the scripted end-to-end tests in `crates/harness/tests/`) and, for the surfaces, in
headless Chromium against a mocked bridge. Ticked = met; the evidence is in the parentheses.
What could not be settled is listed after the checklist as a known gap, not deleted.

**Follow-up pass, 2026-11-07.** A fresh-eyes review of the build found four acceptance-criteria
defects, now fixed with tests: `level` was missing from the teach `question_ask` schema; a plan could
reintroduce hunts on a course or exam goal; `session_state.hunt` had no per-hunt state, so an earlier
section's hunt card read as live; calibration dropped probe verdicts. The bullets they touch cite the
new evidence.

**Follow-up pass, 2026-11-29.** A review of the code against this document found three defects,
now fixed with tests:
- A known section was refuted only when the tutor graded the miss. A wrong choice answer and an
  "I don't know" are graded by the app, so neither wrote `knownRefuted` and the section still closed
  on one later pass. `Harness::answer` now refutes on a miss it grades itself (e2e
  `a_miss_graded_by_the_app_refutes_the_known_section`).
- Once the learner had switched a hunt on, the planner could no longer revise the plan after that
  section was completed: replay writes the toggle onto `hunt.enabled`, `plan_write` may never send
  it, and the completed-section comparison read the difference as a change. The comparison now
  leaves out `hunt.enabled`, as it does install state (unit test
  `a_completed_section_whose_hunt_the_learner_switched_on_can_be_restated`).
- An "I don't know" on a check left no entry in the node's checks, so the pass that followed it
  counted as the idea's first check and `section_done` asked for a third question (§13.2 says "an
  earlier answered check"). Replay now records it with the verdict `dontknow`: never a pass, never
  in calibration, and the earlier check the re-check gate looks for (unit test
  `a_dont_know_on_a_check_is_the_ideas_earlier_answered_check`).

**Levels**
- [x] `levels` flag on; `targetLevel` on every section; `level` on every probe and check question.
  (`agent.rs:341` sets the flag; `question_ask` refuses a probe or check without a level, `agent.rs:2549`; the measure schema lists `level` as required and the teach schema offers it with the rule in its description — not as required, because a `predict` carries none — `tools.rs` `question_ask`, test `goal_and_question_schemas_carry_the_learning_system_fields`; `probe_done` carries `levelReached`, `tools.rs` schema; the plan schema offers `targetLevel` on each section, `tools.rs:363`, and `check_plan` refuses an unknown one.)
- [x] `section_done` refused without a passing check at target level; the error names the level.
  (`close_problems`, `agent.rs:2804`; `state.rs:449`; test `section_done_needs_a_passing_check_at_the_target_level`.)
- [x] `section_done` refused until the pass at the target level is a delayed re-check (added 2026-11-24, §13.2).
  (`close_problems` and `SessionState::section_rechecked_at`; unit test `the_target_level_check_must_be_a_delayed_recheck`; the four scripted flows that close a section now ask a second check; refused once and then met in the real-model run, §13.6.)
- [x] Highest level per node derived from ops, not stored; Map shows "Reached · Aim".
  (`replay.rs` `record_verdict` + `node_levels` test; `ui/map.js:469`; verified in Chromium: the idea's description read "Reached: Use · Aim: Analyze".)
- [x] No level stored on graph nodes or edges. (`knowledge.rs` has no level field.)

**Starting point**
- [x] `new` → zero probe questions, `probe_done` succeeds after the brief; `quick` → ≤ 5 probe questions.
  (`gate_question`/`probe_done`, `agent.rs:2549`, `973`; tests `starting_point_new_refuses_probe_questions_and_quick_limits_them` and `a_new_learner_is_not_probed_and_the_plan_is_built_from_the_brief`.)
- [x] Default persisted in settings and used on the next session.
  (`config.rs` `startingPoint`; `agent.rs:859` fills it into `goal_set`; test `a_course_goal_normalises_explore_depth_and_starting_point`; Settings group sends `set_starting_point`, verified in Chromium.)

**Plan controls**
- [x] "⋯" hides all controls by default; edits batch; one `planEdit` per send; Approve disabled while edits are pending.
  (`ui/cards.js::planCard`; test `edit_plan_writes_one_op_and_one_planner_job`; verified in Chromium: four closed panels, one `edit_plan` with the flat edits object, no Approve button and the primary reading "Send changes".)
- [x] "Parts I already know" → split, greyed known section; one check closes it; a miss writes `knownRefuted`, no planner job, normal gate after.
  (the split is the planner's job from the `planEdit` request: `PLAN_EDIT_RULES`, `agent.rs`; the card greys `assumedKnown`, `ui/cards.js`; tests `a_known_section_closes_on_one_check_at_its_target_level`, `a_missed_check_refutes_the_known_section`; browser: known greyed, refuted normal.)
- [x] `plan_ask` renders on the card and resumes the planner.
  (`tools.rs` `plan_ask`; `Harness::answer_plan_question`; test `a_planner_question_pauses_the_plan_and_the_answer_resumes_it`; browser: the question above the sections, the answer sent, the block locked.)
- [x] Explicit section settings survive later depth/style changes.
  (instruction in `planner/base.md:124` and in the job's own `PLAN_EDIT_RULES`, so it does not depend on the prompt's flag; planner behaviour, so not machine-checkable — see the gaps.)

**Hunts**
- [x] Explore defaults off, unasked, for course and exam goals.
  (code forces `off` for `course`/`exam`, `agent.rs:855`; `measure.md` says "set `off` and don't ask"; test `a_course_goal_normalises_explore_depth_and_starting_point`.)
- [x] A course or exam goal never gets hunts, even when the plan declares its own explore on.
  (`validate_plan` compares the section's hunt against the goal's `purpose`, not only the plan's `explore`, `tools.rs::goal_purpose`; test `a_course_or_exam_goal_never_gets_a_hunt` and e2e `a_course_goal_never_gets_hunts`, which refuses `section \`s1\` marks a hunt available, but this is a \`course\` goal`.)
- [x] Planner can't enable hunts; can't mark them available with explore off.
  (`tools.rs:617,628`; test `plan_write_refuses_an_enabled_hunt_and_a_hunt_with_explore_off`.)
- [x] Each hunt keeps its own state; a card can't be driven once its section has moved on.
  (`SessionState.hunts` holds every `huntSend`'s record in op order, `replay.rs::hunt_states`, `hunt` stays the current section's; `applyHuntStates` resolves each card by `huntId` and `huntCard` renders a card whose section isn't current as closed, `ui/cards.js`; unit test `every_hunt_keeps_its_own_state_across_sections`, e2e `a_hunt_in_an_earlier_section_stays_finished` (return refused as "already finished"), browser: a skipped card and a stale `out` card both render without a form while the live one keeps its return form.)
- [x] Hunt card has question, where to look, what to bring back; skip works before and during.
  (`ui/cards.js::huntCard`; `hunt_skip`; browser: the question, both places, the four things to bring back, and Skip hunt on a card nothing has been entered on; test `skipping_a_hunt_starts_teaching_normally`.)
- [x] Return accepts notes, links, files, nothing required.
  (`Harness::hunt_return` reads all three, all optional; browser: an empty return sends `payload: {}`, notes and links send when filled.)
- [x] Debrief recorded before teaching questions; claims sorted into the five verdicts; off-route items in `frontier.jsonl`.
  (`gate_question` teach gate; `debrief_record` verdict enum; `frontier.rs`; test `a_hunt_runs_send_return_debrief_then_teaching`, `a_frontier_item_opens_a_new_session`.)
- [x] No hunt or debrief op counts toward `section_done`.
  (`close_problems` reads only graded checks; the same hunt test asserts the refusal after a debrief.)

**Field guide**
- [x] Brief has `discourse` and `venues`; the close shows now/later venues; `pass` shows only `ask` venues; the Map shows the guide per topic.
  (`jobs/researcher.md` under `field_guide`; `Composer::session_state` Field guide block; `graph::GraphOp::Venue` + `KnowledgeMap.topic_venues`; `ui/fieldguide.js`; browser: now/later in the close, only Ask at `pass`, the Map's topic panel, and a topic card carrying its own plus its descendants' venues.)

**Calibration**
- [x] Hidden below 20 graded answers per plan and below 5 per bucket; ±15-point rule; numbers match the ops.
  (`replay.rs::calibration`; tests `calibration_needs_twenty_graded_answers_with_a_confidence`, `calibration_reports_buckets_with_five_answers_and_names_only_wide_gaps`; browser: the close and Map lines match the block verbatim, and nothing shows below the threshold.)
- [x] Every graded answer counts, probe answers included; "I don't know" contributes no confidence.
  (`record_verdict` returns every graded `question_ask` answer for calibration and keeps only `check` questions on a real node in `checks`/`node_levels`, so `node_passed` and the section gates never see a probe; test `a_probe_answer_counts_towards_calibration`.)

**General**
- [x] Each flag is turned on in the same change as its code; with all flags off, prompts compose exactly as before.
  (`agent.rs:341–361`; test `compose_every_agent_phase_and_mode_with_every_flag_off`, which also pins the one unflagged wording fix in `teach.md`; with every flag on, `compose_every_agent_phase_and_mode_with_every_flag_on` proves no placeholder is left unresolved.)
- [x] Every new tool name and field matches `crates/harness/prompts/README.md`.
  (`hunt_send`, `debrief_record`, `frontier_park`, `plan_ask`, the `goal_set`/`probe_done`/`plan_write` fields and the op/record names.)

### Known gaps (not settled by this build)

1. **Real-model runs are few.** Level tagging consistency, hunt eligibility judgement, the known-section
   split, the planner honouring explicit section settings, and the debrief's sorting are proven only
   against the scripted provider and the prompts; they are model behaviour. The teach phase has had
   one real run per changed mode (§13.6); measuring, planning and hunts have had none.
2. **`targetLevel` is required on new sections (built 2026-11-13).** `plan_write` refuses a section
   without one, except a section that an older plan (written before levels) already held without a
   level: revising such a plan stays possible, and that section keeps having no level gate. A
   section that had a level can't lose it. App-written revision sections are exempt.
3. **The graph-dependent parts are partly built; the rest still waits** (§2, §5, §6): the graph
   exists and its builder job runs, but the `heuristic` node kind with `attribution`/`scope`,
   `hunt` provenance on nodes (and its `unverified` state until the debrief) and calibration per
   topic are not built (the coach's critique and design-to-constraints problems are built:
   `problem_commit` `type: critique | design`, with a rubric required for design). **Venues are built**: the builder submits a `venue` op per topic (`crates/harness/src/graph/`),
   the read model aggregates own plus descendants, and the Map shows them. The honest residue is
   the builder's judgement — a venue only reaches its topic because the model named one, and no
   code checks that the topic is the right one — and the learner cannot edit or remove a venue in
   the UI yet (a correction means a later builder run restating the row, or a hand edit of
   `graph/ops.jsonl`).
4. **"The same controls are available on the plan sheet during teaching" (§4) is built (2026-11-12).**
   While teaching, the sheet's topic boxes carry the card's "⋯" and side drawer, its Sections drawer
   carries the plan options and an "Options" per section, and pending edits go out as one
   `edit_plan` through the same planner job (`docs/ui-design.md` §7.2.9). What differs from the
   card: a finished section offers no edits ("Change plan" can still ask to revisit it), and there
   are no install chips mid-lesson.
5. **The Map's session-derived lines still come from one session.** The confidence line and the
   frontier list are read from the newest Learn session because the Map has no plan grouping. That
   no longer applies to the guide: venues are per topic and render with no session at all. Two
   related limits remain: a topic with venues but no claims has no cluster, so the guide panel does
   not list it as a row (its venues still appear in its parent's row and on an idea's card), and
   no learner-side venue editing exists (gap 3).

---

## 11. Risks and open questions

1. **Level tagging reliability:** whether models tag checks consistently at four levels is untested **[inference]**. Mitigation: log the levels, and spot-check a sample of sessions.
2. **Hunt eligibility** is the planner's judgement; it may suggest hunts on settled material. Mitigation: the learner decides anyway, and suggestions are measured (shown vs. enabled vs. skipped).
3. **Debrief length:** a big hunt return can make the debrief turn long. The tutor should debrief only claims that bear on the section, and park the rest.
4. **Venue quality and currency:** forums and Discords move. Venues carry the date the brief found them and are re-checked by research when shown months later.
5. **Calibration on small samples:** thresholds keep noise down but don't remove it; the wording stays observational.

---

## 12. Sources

All DOIs below were checked against Crossref on 2026-11-06, except the book.

Levels and depth
- Krathwohl, D. R. (2002). A revision of Bloom's taxonomy: An overview. *Theory Into Practice*, 41(4). https://doi.org/10.1207/s15430421tip4104_2
- Bloom, B. S. (1984). The 2 sigma problem: The search for methods of group instruction as effective as one-to-one tutoring. *Educational Researcher*, 13(6). https://doi.org/10.3102/0013189X013006004
- Agarwal, P. K. (2019). Retrieval practice & Bloom's taxonomy: Do students need fact knowledge before higher order learning? *Journal of Educational Psychology*, 111(2). https://doi.org/10.1037/edu0000282
- Lemons, P. P., & Lemons, J. D. (2013). Questions for assessing higher-order cognitive skills: It's not just Bloom's. *CBE—Life Sciences Education*, 12(1). https://doi.org/10.1187/cbe.12-03-0024

Starting point
- Richland, L. E., Kornell, N., & Kao, L. S. (2009). The pretesting effect: Do unsuccessful retrieval attempts enhance learning? *Journal of Experimental Psychology: Applied*, 15(3). https://doi.org/10.1037/a0016496
- Pan & Carpenter (2023), prequestions: cited in `docs/ui-design.md` §2.6.
- Kalyuga, S., Ayres, P., Chandler, P., & Sweller, J. (2003). The expertise reversal effect. *Educational Psychologist*, 38(1). https://doi.org/10.1207/S15326985EP3801_4

Learner control
- Kirschner, P. A., & van Merriënboer, J. J. G. (2013). Do learners really know best? Urban legends in education. *Educational Psychologist*, 48(3). https://doi.org/10.1080/00461520.2013.804395
- Patall, E. A., Cooper, H., & Robinson, J. C. (2008). The effects of choice on intrinsic motivation and related outcomes: A meta-analysis. *Psychological Bulletin*, 134(2). https://doi.org/10.1037/0033-2909.134.2.270

Hunts, exploration, community
- Schwartz, D. L., & Bransford, J. D. (1998). A time for telling. *Cognition and Instruction*, 16(4). https://doi.org/10.1207/s1532690xci1604_4
- Schwartz, D. L., & Martin, T. (2004). Inventing to prepare for future learning. *Cognition and Instruction*, 22(2). https://doi.org/10.1207/s1532690xci2202_1
- Sinha, T., & Kapur, M. (2021). When problem solving followed by instruction works: Evidence for productive failure. *Review of Educational Research*, 91(5). https://doi.org/10.3102/00346543211019105
- Loibl, K., Roll, I., & Rummel, N. (2017). Towards a theory of when and how problem solving followed by instruction supports learning. *Educational Psychology Review*, 29. https://doi.org/10.1007/s10648-016-9379-x
- Alfieri, L., Brooks, P. J., Aldrich, N. J., & Tenenbaum, H. R. (2011). Does discovery-based instruction enhance learning? *Journal of Educational Psychology*, 103(1). https://doi.org/10.1037/a0021017
- Kirschner, P. A., Sweller, J., & Clark, R. E. (2006). Why minimal guidance during instruction does not work. *Educational Psychologist*, 41(2). https://doi.org/10.1207/s15326985ep4102_1
- Gruber, M. J., Gelman, B. D., & Ranganath, C. (2014). States of curiosity modulate hippocampus-dependent learning via the dopaminergic circuit. *Neuron*, 84(2). https://doi.org/10.1016/j.neuron.2014.08.060
- Vakkari, P. (2016). Searching as learning: A systematization based on literature. *Journal of Information Science*, 42(1). https://doi.org/10.1177/0165551515615833
- Lave, J., & Wenger, E. (1991). *Situated Learning: Legitimate Peripheral Participation.* Cambridge University Press. (Book; no DOI.)

Evidence over feeling, calibration
- Fisher, M., Goddu, M. K., & Keil, F. C. (2015). Searching for explanations: How the Internet inflates estimates of internal knowledge. *Journal of Experimental Psychology: General*, 144(3). https://doi.org/10.1037/xge0000070
- Dunlosky, J., & Rawson, K. A. (2012). Overconfidence produces underachievement: Inaccurate self evaluations undermine students' learning and retention. *Learning and Instruction*, 22(4). https://doi.org/10.1016/j.learninstruc.2011.08.003
- Deslauriers, L., et al. (2019). Measuring actual learning versus feeling of learning in response to being actively engaged in the classroom. *PNAS*, 116(39). https://doi.org/10.1073/pnas.1821936116
- Rozenblit, L., & Keil, F. (2002). The misunderstood limits of folk science: An illusion of explanatory depth. *Cognitive Science*, 26(5). https://doi.org/10.1207/s15516709cog2605_1
- Kornell, N., & Bjork, R. A. (2008). Learning concepts and categories: Is spacing the "enemy of induction"? *Psychological Science*, 19. https://doi.org/10.1111/j.1467-9280.2008.02127.x
- Roediger, H. L., & Karpicke, J. D. (2006). Test-enhanced learning: Taking memory tests improves long-term retention. *Psychological Science*. https://doi.org/10.1111/j.1467-9280.2006.01693.x

Review, 2026-11-24 (§13). Looked up through OpenAlex by DOI; abstracts read for all, full text for Pan & Carpenter 2023, Schroeder & Kucera 2022, Cullen et al. 2018, Bastani et al. 2025 and Kestin et al. 2025. Volume and issue are left out because they were not checked.
- Kapur 2014, productive failure in learning math — https://doi.org/10.1111/cogs.12107
- Soderstrom & Bjork 2015, learning versus performance — https://doi.org/10.1177/1745691615569000
- Pan & Carpenter 2023, prequestioning and pretesting effects — https://doi.org/10.1007/s10648-023-09814-5
- Ashman, Kalyuga & Sweller 2020, problem solving or explicit instruction first — https://doi.org/10.1007/s10648-019-09500-5
- Koedinger & Aleven 2007, the assistance dilemma — https://doi.org/10.1007/s10648-007-9049-0
- Schroeder & Kucera 2022, refutation text meta-analysis — https://doi.org/10.1007/s10648-021-09656-z
- Bisra et al. 2018, self-explanation meta-analysis — https://doi.org/10.1007/s10648-018-9434-x
- Alfieri, Nokes-Malach & Schunn 2013, learning through case comparisons — https://doi.org/10.1080/00461520.2013.775712
- Kang, McDermott & Roediger 2007, test format and feedback — https://doi.org/10.1080/09541440601056620
- Rowland 2014, testing effect meta-analysis — https://doi.org/10.1037/a0037559
- Latimier, Peyre & Ramus 2021, spaced retrieval practice meta-analysis — https://doi.org/10.1007/s10648-020-09572-8
- Huelser & Metcalfe 2012, related errors help — https://doi.org/10.3758/s13421-011-0167-z
- Grimaldi & Karpicke 2012, when retrieval attempts enhance encoding — https://doi.org/10.3758/s13421-011-0174-0
- Pan & Rickard 2018, transfer of test-enhanced learning — https://doi.org/10.1037/bul0000151
- Rawson & Dunlosky 2011, how much retrieval practice is enough — https://doi.org/10.1037/a0023956
- Barbieri et al. 2023, worked examples meta-analysis — https://doi.org/10.1007/s10648-023-09745-1
- Renkl, Atkinson, Maier & Staley 2002, fading worked examples — https://doi.org/10.1080/00220970209599510
- Salden, Aleven, Schwonke & Renkl 2010, adaptive fading — https://doi.org/10.1007/s11251-009-9107-8
- Kalyuga, Chandler, Tuovinen & Sweller 2001, when problem solving beats worked examples — https://doi.org/10.1037/0022-0663.93.3.579
- Paas & van Merriënboer 1994, variability of worked examples — https://doi.org/10.1037/0022-0663.86.1.122
- Catrambone 1998, the subgoal learning model — https://doi.org/10.1037/0096-3445.127.4.355
- Große & Renkl 2007, finding and fixing errors in worked examples — https://doi.org/10.1016/j.learninstruc.2007.09.008
- Brunmair & Richter 2019, interleaving meta-analysis — https://doi.org/10.1037/bul0000209
- Kang & Pashler 2012, spacing and discriminative contrast — https://doi.org/10.1002/acp.1801
- Pashler & Mozer 2013, when fading helps perceptual category learning — https://doi.org/10.1037/a0031679
- Maddox, Ashby & Bohil 2003, delayed feedback in category learning — https://doi.org/10.1037/0278-7393.29.4.650
- Miyatsu, Gouravajhala, Nosofsky & McDaniel 2019, feature highlighting — https://doi.org/10.1037/xlm0000538
- Carvalho & Goldstone 2014, category structure and interleaving — https://doi.org/10.3758/s13421-013-0371-0
- Cullen, Fan, van der Brugge & Elga 2018, argument visualization field study — https://doi.org/10.1038/s41539-018-0038-5
- Lord, Lepper & Preston 1984, considering the opposite — https://doi.org/10.1037/0022-3514.47.6.1231
- Abrami et al. 2015, teaching critical thinking meta-analysis — https://doi.org/10.3102/0034654314551063
- Kuhn & Crowell 2011, dialogic argumentation — https://doi.org/10.1177/0956797611402512
- Nussbaum & Schraw 2007, argument–counterargument integration — https://doi.org/10.3200/JEXE.76.1.59-92
- Reisman 2012, Reading Like a Historian — https://doi.org/10.1080/07370008.2011.634081
- Nievelstein, van Gog, van Dijck & Boshuizen 2013, worked examples in legal reasoning — https://doi.org/10.1016/j.cedpsych.2012.12.004
- Rourke & Sweller 2009, worked examples with ill-defined problems — https://doi.org/10.1016/j.learninstruc.2008.03.006
- Kyun, Kalyuga & Sweller 2013, worked examples in essay writing — https://doi.org/10.1080/00220973.2012.727884
- Costa, Miranda & Melo 2021, 4C/ID meta-analysis — https://doi.org/10.1007/s10984-021-09373-y
- Endres, Carpenter & Renkl 2024, constructive retrieval — https://doi.org/10.1016/j.learninstruc.2024.101974
- Van der Kleij, Feskens & Eggen 2015, feedback in computer-based learning — https://doi.org/10.3102/0034654314564881
- Jönsson & Svingby 2007, scoring rubrics — https://doi.org/10.1016/j.edurev.2007.05.002
- Bastani et al. 2025, generative AI without guardrails — https://doi.org/10.1073/pnas.2422633122
- Kestin et al. 2025, AI tutoring versus active learning — https://doi.org/10.1038/s41598-025-97652-6

§14, 2026-12-04. Looked up through OpenAlex by DOI; abstract read.
- VanLehn 2011, human tutoring, intelligent tutoring systems and other tutoring systems compared — https://doi.org/10.1080/00461520.2011.611369

---

## 13. Review against the research (2026-11-24)

The teaching methods were checked against 35 of the sources this document and `architecture.md` cite and about 80 more, mostly meta-analyses. Most of it rests on abstracts. This section records what the review changed and why; the corrected citations are in §1 and §5.

### 13.1 Analyze and Design are taught, not only checked

**Before.** A target level changed which checks a section needed and nothing about how it was taught. At depth `deep`, a learner was taught in the section's mode and then met an analyze or design check cold.

**Now.** `tutor/phases/teach.md` ("Teaching `analyze` and `design`") adds three moves before the target-level check, in every mode: the tutor models one analysis or design and gives the reason for each decision; a second case arrives with its opening done and the learner finishes it (tagged one level below the target); a third case is all theirs. A move the learner already performs is skipped.

**Why.**
- Worked examples keep helping in less structured tasks: legal reasoning, for advanced students as well as novices (Nievelstein et al. 2013); recognising designers' styles (Rourke & Sweller 2009); essay writing, more so the less the learner knows (Kyun, Kalyuga & Sweller 2013).
- Programmes built on whole tasks with support that fades (the 4C/ID model) show d = 0.79 on performance (Costa, Miranda & Melo 2021).
- For routine tasks, examples stop helping once the learner has experience (Kalyuga et al. 2001), which is why a move can be skipped. In the legal-reasoning study that reversal did not appear, which is why the modelled case is not skipped merely because the learner knows the facts.

Open checks at these levels are graded against criteria written in `answer` before asking, with one passing answer and one near-miss; the coach commits the same two anchors with a design rubric. Rubrics score more reliably when they are analytic, topic-specific and come with exemplars (Jönsson & Svingby 2007).

### 13.2 The exit check is a delayed re-check

**Before.** Every mode except fact asked its check in the same turn as the explanation, and `section_done` rested on those checks.

**Why that is weak.** Performance right after instruction is an unreliable sign of learning (Soderstrom & Bjork 2015). In Roediger & Karpicke (2006), restudying beat testing at 5 minutes and lost at 2 days and 1 week: what is measured at once and what lasts can point in opposite directions.

**Now** (gate 3 in §2). The passing check at the target level must be a re-check: a fresh question on an idea that already has an answered check, with at least one other question answered in between when the section has several ideas. In a one-idea section the second check of the idea is enough, because there is nothing to put in between. `SessionState::section_rechecked_at` reads the order questions were answered in (`answered_order`, set at replay; a question set aside has no place). The refusal tells the tutor what to ask next.

**Exempt:** a known section (nothing was taught, so nothing is fresh) and a merge's revision section (its ideas were taught in other sessions).

**Cost:** about one extra question per section.

| Alternative | For | Against |
|---|---|---|
| A prompt rule only | No code | In Kestin et al. (2025) a system prompt alone could not hold a sequence; every other exit rule here is a gate |
| A time delay (minutes since the idea's first check) | Closer to the studies | Punishes fast learners and rewards idling; turn order is what the tutor controls |
| Leave it to later practice | Simple; practice is where retention is built | The section gate decides what the next section builds on, within the same sitting |
| **A re-check with another question in between** (chosen) | Cheap, enforceable, uses what the op log already holds | One question between two checks is a short delay; practice (§13.4) carries the rest |

### 13.3 Changes inside the modes

| Mode | Change | Why |
|---|---|---|
| mechanism | Two small cases side by side before the general rule; the rule stated after the learner says what they share | Case comparison d = 0.50, larger when learners look for similarities and the principle comes after (Alfieri et al. 2013) |
| procedure | The worked example groups its actions under subgoals named by what they achieve | Labelled subgoals improved solving of novel problems; abstract labels more than surface ones (Catrambone 1998) |
| perceptual | The deciding feature is marked on the picture, not described under it (§13.5) | Captions did not help; the same words attached to the image region did (Miyatsu et al. 2019) |
| perceptual | "Never several of one category in a row" now applies to categories that can be confused; a short run is allowed at the very start for obviously different ones | Interleaving helps most when categories are similar (Brunmair & Richter 2019); blocking was better for low-similarity categories (Carvalho & Goldstone 2014) |
| argument | The learner writes the objection and the reply before the tutor gives the standard ones; then the tutor argues the other side for a few exchanges | Dialogue beat essay practice for argument skill (Kuhn & Crowell 2011); dialogue is a named moderator in Abrami et al. (2015) |
| argument | A document is sourced before it is weighed: who, when, for whom, what the author could know, whether an independent source agrees | Historians and students differ in how they evaluate documents (Wineburg 1991); a document-based curriculum improved historical thinking (Reisman 2012) |
| argument | The criteria for an open answer are stated in the prompt | Stating criteria gave better-integrated arguments (Nussbaum & Schraw 2007) |
| all (`explain` checks) | A strong check asks for the learner's own example | Self-generated examples improved comprehension; provided ones did not (Endres, Carpenter & Renkl 2024) |

**Checked and left as they were:** predict then resolve (Richland et al. 2009; refutation text g = 0.41, 0.28 after bias adjustment, Schroeder & Kucera 2022); building the explanation on the learner's attempt (Loibl et al. 2017); small checkable steps (self-explanation g = 0.55, Bisra et al. 2018); `expository` for steps beyond cold reasoning (Ashman et al. 2020); free recall with feedback (Kang et al. 2007; Rowland 2014); no prediction for arbitrary facts (Huelser & Metcalfe 2012; Grimaldi & Karpicke 2012); testing both directions (Pan & Rickard 2018); worked example → completion → solo, with the last steps left to the learner first (Renkl et al. 2002) and fading by success (Salden et al. 2010); error-finding last (Große & Renkl 2007); contrast pairs (Kang & Pashler 2012); easy to hard (Pashler & Mozer 2013); immediate feedback in drills (Maddox et al. 2003); argument mapping with feedback (Cullen et al. 2018, not randomised); the steelman (Lord et al. 1984).

### 13.4 First practice after teaching, and reminders

**Before.** Home's "Due for review" block listed only ideas whose estimated recall had fallen below 0.9. An idea taught yesterday and never practised stayed out of sight until it decayed, although its only evidence was a check passed moments after its explanation (§13.2).

**Now.**
- `NodeState.practised` is derived from the outcome log: true once a `stream`, `set` or `exam` outcome stepped the node. Teaching checks and predictions don't count.
- The review queue lists due ideas first, in the old order, then ideas that are not due, were never practised, and whose last graded answer falls on an earlier day of the learner's calendar (`reason: "unpractised"`; the UI sends its UTC offset).
- The scheduler ranks such ideas right after due ones: misconception, due, unpractised, weak, layer, new, review. So Home's Practise button serves what the block lists.
- **Next day, not at once.** A finished session already offers "Practise these ideas" (`ui-design.md` §7.9). The block waits a day because the gap is what makes the first practice count: spaced beats massed retrieval practice by g = 0.74 (Latimier et al. 2021), and across sessions it is the relearning, more than how often an item was recalled the first time, that carries retention (Rawson & Dunlosky 2011).

**Reminders (phones only).** Settings → Learning → Reminders has a level from 0 to 3 and a time of day (default 18:00):

| Level | Word | Reminders are at least |
|---|---|---|
| 0 (default) | Off | never sent |
| 1 | Weekly | 7 days apart |
| 2 | Every few days | 3 days apart |
| 3 | Daily | 1 day apart |

- A reminder is planned only for a moment at which Home's block would list something, and its text is the block's sentence at that moment ("3 ideas are due: …").
- The plan is made by `harness::reminders::plan`, a pure function of the learner model, the level, the time and the clock. The shell (`crates/app/src/reminders.rs`) cancels the pending reminders and schedules the new plan whenever the setting changes, Home is shown, or the app goes to the background.
- A plan holds at most four reminders. After four ignored ones the app stays quiet until it is opened again.
- The device keeps `reminders.json` (when the last one fired, what is scheduled) next to `settings.json`. It is never synced: each phone reminds for itself.
- Nothing on desktop: the row is hidden, the command does nothing, and the notification plugin is a dependency of the Android and iOS targets only.

**Why off by default and spaced, not louder.** The UI is built to stay out of the way (`ui-design.md` §2.9, §4); a reminder is the one thing the app does unasked, so the learner sets how often.

**Not verified:** the phone code has never been compiled or run, because there is no Android or iOS build on the development machine yet. The planner and the record of what fired are unit-tested.

### 13.5 The deciding feature is marked on the picture

**Before.** After a drill the tutor named the deciding feature in a sentence. It could do no better: drill images went only to the learner's screen, so the model never saw them.

**Why change it.** In a study of learning rock categories, a feature description placed under the image as a caption did not improve learning; the same description tied to the relevant part of the image did, on new examples and after two days (Miyatsu et al. 2019). Showing two examples side by side works as well as interleaving them (Kang & Pashler 2012).

**Now** (`image-set`, `docs/plugins.md` §12). A third tool, `image_set_show`, in two steps:
1. **Look.** The tutor names one or two images from the drill's results. Only the model receives them, small, with a grid of sixteen named cells (A1–D4) drawn on each. Nothing is shown to the learner.
2. **Show.** The tutor calls again with the cells that cover the feature and a note of at most 40 characters. The learner sees each image under its label with those cells outlined and the note on the outline; two images stand side by side.

- The drill's graded items now carry each image's label and file name, which is how the tutor names the image the learner got wrong. Nothing is added to what the learner's drill view receives before answering.
- A model that can't see images is refused both steps and told to show the pair unmarked and say where to look.
- A look costs context (one or two 512-pixel images), which is why it happens on request, for a missed item or a confused pair, not for every item.
- The mode prompt (`tutor/modes/perceptual.md`) says what to do; the plugin's fragment says how.

### 13.6 Real-model run (2026-11-24)

One teach session per changed mode against the configured Tutor model (`claude-sonnet-5-5`), with the measuring and planning phases scripted and a person answering as the learner. This shows the prompts and gates do what they say with one model on one topic each. It says nothing about whether anyone learns more.

| Mode, target | What the tutor did |
|---|---|
| mechanism, `analyze` (dividers and loading, two ideas) | Predict, explain, check for each idea. Then it said the section's target is diagnosis and modelled one before asking the learner to do one alone. It skipped the shared case. `section_done` was refused once by the re-check gate; it then asked a fresh `analyze` question on the first idea and the section closed. |
| procedure, `use` (count words in Python) | A worked example under three named subgoals, a task with the middle part missing, a solo program, then a program with a bug to explain. |
| argument, `analyze` (Singer's drowning child) | Stated the criteria in the prompt and wrote a passing answer and a near-miss in `answer`. Asked for the learner's strongest objection before giving the standard one, then modelled the analysis of that objection and handed the next one to the learner. The run stopped before the argue-it-out step. |
| perceptual, `use` (Doric and Ionic capitals, ten photos) | Ran a drill. For the one missed photo it looked, then showed the photo under its label with both capitals outlined and noted. The outlines sat on the capitals. |

**Seen in these runs:**
- The tutor did not ask the re-check on its own; it called `section_done`, was refused, and then complied. The gate is what makes the rule hold. The section header now says the re-check is owed (§13.8), so the refusal should stop being the first the tutor hears of it.
- One explanation corrected itself in mid-sentence ("let me state it exactly"), and two committed `answer` fields contain a false start. `shared/questions.md` already forbids both, and the model did it anyway; the tool boundary now refuses them (§13.8).
- One message named "the field brief", a working word the learner never saw. Not policed: "node", "edge" and "mode" are real vocabulary, so a word list would refuse legitimate text. It waits for a better test.
- The marked figure was made but not placed in the message; the app appends an unplaced figure after the turn's message.

### 13.7 Checked and left open

- **The fact mode's bar is one delayed correct recall.** Rawson & Dunlosky (2011) recommend three correct recalls in the first session and three spaced relearning sessions, and found the first-session bar matters less once relearning happens. The bar stays; §13.4 is what gets the relearning started.
- **The hint ladder has no direct support.** How much help to give or withhold is an open question (Koedinger & Aleven 2007).
- **A prediction mostly helps what it asked about.** For other material in the same lesson the benefit is inconsistent, and it is smaller than the benefit of a question after teaching (Pan & Carpenter 2023). The prompt already aims each prediction at the step's own problem.
- **Level tagging** (§11, risk 1) is still untested beyond the runs above.
- **Two studies of LLM tutors.** Plain GPT-4 access during practice cut later unassisted exam scores by 17%; a tutor told to give hints and given teacher-written solutions removed the harm and showed no gain (Bastani et al. 2025). A tutor built on active-learning practices, given instructor-written step-by-step solutions, with the app rather than the prompt walking through each part in order, beat an active-learning class over two lessons; retention was not measured (Kestin et al. 2025). Both designs that worked commit the answer before the learner sees anything, and Kestin's enforces the sequence in code, as this harness does.

### 13.8 What a model writes into a call can't be revised (2026-11-24)

A tool call is written once. The learner, or the grader, reads its fields exactly as they were written, and a model that works a case out while writing leaves the working behind: "About 2.4 V... compute: … 1.8 V" as the key an answer is graded against, or "let me state it exactly" in an explanation. `shared/questions.md` already forbade both and the real runs did it anyway; the same pattern is recorded in `docs/claude-subscription.md` for the narration rule (a tool and a prompt rule but no guard: ignored in 3 of 3 runs). So the tool boundary checks, as the other gates do.

- **Final copy, on the call's learner-facing text.** `finalcopy::false_start` looks for the narrow set of phrasings that only occur when a writer corrects themselves. `question_ask` checks `prompt`, `answer`, `explanation`, each `options` entry and `view.task`; `message_send` checks `message`; the coach's problem `statement` and `finalAnswer` are checked too, except that a `critique`'s statement is somebody's flawed working and may hold a hesitation of its own. Fenced code and inline spans are skipped, so a script may contain "wait" or a comment saying "hmm". The refusal names the field and quotes the words, and says to work it out before the call; nothing was shown to the learner. Unit tests: `the_slips_seen_in_real_sessions_are_caught`, `ordinary_prose_passes` ("Wait for the capacitor to charge", "1, 2, 3, ...", "Let me show the general rule"), `code_is_not_read_as_prose`, `a_false_start_is_refused_once_and_an_unchanged_resend_goes_through`.
- **One refusal, not a loop.** A call that repeats, unchanged, the text this check refused last time goes through: the words are then the author's own (a quotation, a problem about a waiter). Only straight after its own refusal; once another refusal or a normal turn has happened in between, the same words are checked again. The refusal text tells the model this.
- **No scratch field (removed 2026-11-30).** `question_ask` used to carry a required `working` field before `prompt`, where the model solved the case first. On `claude-sonnet-5-5` and `claude-opus-5-5` through the subscription, Anthropic refused every request that offered the tool (`stop_reason: "refusal"`, category `reasoning_extraction`): with `working` removed from the schema the same blank-chat request went through 6 of 6 times, and with it the request was refused 4 of 4. The tool description and `shared/questions.md` now say to call it only once the whole question is settled; the model reasons before the call, and `check` still verifies a computed answer.
- **`check`, the coach's check script on a tutor question.** For an answer that was computed, the tutor adds a short Python script that prints it; the app runs it through the CAS engine (SymPy loaded) before the learner sees the question and refuses the call when the printed value and `answer` disagree, or when the script fails. A device with no `python3` asks the question unverified, as the coach's check does (`practice::answer::Check::Skipped`).
- **The section header says the re-check is owed.** `section.recheck` carries one of "done", "still owed. …" (with what to ask), "not needed: …" or "(none)", from `recheck_status` over the same state `close_problems` reads. The tutor then asks the re-check itself instead of learning about it from a refused `section_done`. Unit test: `the_section_header_says_when_the_recheck_is_still_owed`; end to end: `a_question_is_final_copy_and_agrees_with_its_check_script`.

**Left open.**
- Whether the real Tutor model now complies with fewer refused calls. The guard costs one extra call when it trips, and it has only been exercised against a scripted model so far [inference].
- The numeric comparison is the coach's: a script that prints `3000` for an answer written `3 kΩ` is refused, because the commit compares at the coarse precision of the answer. The tool description says to print the answer as written; a model that ignores it loses a call, not correctness.
- Working words in prose ("the field brief") stay unpoliced, for the reason in §13.6.

#### Compared with LearnHarness (2026-11-28)

LearnHarness (`github.com/amosblomqvist/learnharness`) is the setup where this sloppiness was not seen, and reading it found one cause in this harness that is not prompt wording at all.

- **The schema order was alphabetical on the wire.** `serde_json` without `preserve_order` keeps `json!` objects sorted, so `question_ask` reached the model as `answer, check, explanation, format, level, nodeId, options, prompt, role, view, working`: the committed key first and the scratch field last. LearnHarness orders `explanation` immediately before `correctAnswer` and says why in `core/question-core.ts`: "models emit tool args in schema order". Ours told the model, in the order it writes arguments, to commit the answer and work it out afterwards. Fixed in the workspace dependency (`preserve_order`), so a schema now keeps its written order; regression test `question_fields_reach_the_model_in_authoring_order` pins `working` before `prompt` before `options` before `answer` on the wire.
- **Their guard shape is the same; their text has less room to leak.** Question calls validate at the boundary and return their problems to the model to retry (`invalidInputResult`), as this harness's gates do. They have no prose heuristic like `false_start`; their multiple-choice key is an option value (`"a"`), so a key cannot hold working, and their free-recall key is the full answer in the model's own words, which is meant to be prose. This harness asks for a terse key plus a learner-facing explanation, so the same slip lands in a field that is graded against.
- **Prose through a tool argument is not this harness's quirk.** LearnHarness routes every learner-facing Claude message through `send_to_user` for the same reason this harness has `message_send`: Claude's plain reply text can be delivered as summarized thinking. Its `narration-guard.ts` is the same guard this repo has. Both harnesses therefore ask a model to write teaching prose inside a call; the pressure is the same.

So the sloppiness is not mostly bad prompt doctrine — the tests and the orders above remove the structural part. The `false_start` check stays as a narrow net for what order cannot fix: a model recomputing while it writes.

---

## 14. At depth `deep`, a prediction that falls short is asked again (2026-12-04)

**Before.** A step got one prediction. Whatever the learner answered, the next turn resolved it and taught the step (`tutor/phases/teach.md`, the rhythm). A learner whose first attempt was half-way there was told the rest.

**Now** (`teach.md`, "When a prediction falls short", behind the `predict_again` flag). The tutor says what holds in the attempt and where it breaks, without stating the step, and asks a narrower follow-up prediction. It repeats while each attempt moves, and teaches the step as soon as one of these holds:
- the learner reached it (the tutor then states it exactly, in the section's words and notation);
- two attempts in a row added nothing: the same answer, a guess, an "I don't know" with no reasoning;
- the only follow-up left would hold the step in its own prompt;
- the learner asks to be told.

A "what comes next?" inside a procedure's worked example still gets one attempt.

**Only at `deep`.** `SessionState::predict_again` is true when the plan's depth is `deep`, and the flag is set on each compose. Every other plan keeps one prediction per step: `pass`, which is what an exam or course goal usually is; `solid`, the depth a goal gets when none is named; and a plan that names no depth. Depth is the learner's own control (§4), so this follows principle 1: the learner says how far, and the method follows.

**Why.**
- The benefit of attempting before instruction does not need the attempt to succeed, but more attempts are not wasted: in Kapur (2014) the number of solutions students generated predicted what they learned. That finding is a correlation.
- Discovery with feedback, scaffolding and elicited explanations beats other instruction (d = 0.30), while unassisted discovery loses to explicit instruction (d = −0.38) (Alfieri et al. 2011). So every round carries feedback on the attempt, and a bare "try again" is never the follow-up.
- Why not at `pass`: the gain from problem solving before instruction is in conceptual understanding and transfer, and both orders reach high procedural knowledge (Kapur 2014). A `pass` plan aims at `use`, and exam mode spends the learner's time on coverage (`planner/exam.md`).
- Why not at `solid`: the repetition itself has no direct support. Studies of attempting before instruction test one attempt. A review of tutoring experiments found step-based tutoring systems (d = 0.76) nearly as effective as human tutors (d = 0.79) (VanLehn 2011). The same review is reported to find no further gain from interaction finer than a step, which is what a follow-up prediction is; that was not checked here, and the abstract doesn't state it. So the rounds may cost time and add nothing. `solid` is the default depth, and a rule this uncertain should not be a default: only a learner who set the plan to `deep` gets it.

**The stopping rule is a judgement.** No study cited here sets the number of rounds; how much help to withhold is open (§13.7, Koedinger & Aleven 2007). "Two attempts in a row that add nothing" is chosen because further rounds would then produce guesses **[inference]**. The third condition guards against a chain of leading questions that hands the step over piece by piece while the learner feels they derived it **[inference]**.

**Not a gate.** Whether an attempt moved is a reading of the learner's reasoning, which code can't make, so this is a prompt rule. Prompt rules without a gate have been ignored before (§13.2, §13.6). What code does guarantee:
- the rule is absent from the teach prompt of every plan whose depth is not `deep` (e2e `only_a_deep_plan_asks_a_prediction_again`);
- a follow-up can't repeat a prompt the learner already answered (gate 9, §8);
- a prediction counts nowhere (the gates, calibration, the learner model), so extra rounds can't distort them.

**Not verified.** No real-model run. Composition and the depth rule are tested against the scripted provider only.

| Alternative | For | Against |
|---|---|---|
| One prediction, then teach (before) | Fast; the attempt already gives the pretesting benefit | Tells a learner who was one question away |
| Repeat until the learner derives it, with no stop | The idea always comes from the learner | A step out of reach turns into guessing; hints add up to the answer; no bound on time |
| A fixed cap on follow-ups | Enforceable in code | Cuts off a learner who is still moving, and spends rounds on one who is not |
| On at every depth | One behaviour | Costs turns where the plan targets routine `use` before a deadline |
| On at `solid` and `deep` (built first, narrowed the same day) | Reaches every learner who did not ask to just pass | `solid` is the default, so an unproven rule that costs turns would be on for most plans |
| Decide by purpose (off for exam and course goals) | Matches hunts (§5) | A learner preparing for an exam who chose `deep` has said they want it |
| **Follow-ups while the reasoning moves, at depth `deep`** (chosen) | The learner reaches more steps themselves; bounded by progress; only where the learner asked for depth | A prompt rule only; "moved" is the tutor's judgement; tied to depth, so it can't be switched on its own |

## 15. YouTube: read, listed in the field guide, followed as a course (2026-12-06)

**Before.** A YouTube link was fetched like any web page. The page's own text holds none of what is said in the video (the captions are loaded by script), so the researcher could name a video but not read it **[inference]**: the old path was not run against a video before it was replaced. Hunt cards could already send a learner to a `video` (§5), by name only.

**Now.** One module, `crates/harness/src/youtube.rs`, and three uses of it.

1. **A video link reads as what is said in it.** For a YouTube link, `page_fetch` (the researcher) and `live_search_fetch` (the tutor, when the `live-search` plugin is on) return the title, channel and length, which captions these are (written by a person, or generated automatically), the description, and the captions joined into half-minute blocks tagged by time (`[4:10] …`), the way a PDF comes back tagged `[p.N]`. A written track in the language spoken is preferred to the automatic one. The text is cut at about 40k characters like any page; the cut names the time and the link that continues from it (`&t=2590s`), and a link's own `t=` starts the transcript there. So the researcher can quote a video with its time, the tutor can read a video the learner pastes, and a hunt's debrief can compare what the learner reports with what the video says. A playlist link returns the playlist's videos in order with their lengths and links, so the order a recorded course teaches in can be read too.
2. **The researcher lists videos in the field guide.** `video_search { query }` returns up to ten videos with link, channel, length, views and age. Where a strand is easier to see than to read, the scope brief lists up to four videos as `reference` venues (§6): the `name` carries the title, the channel and the minutes to watch ("Negative Feedback in Op-Amps (All About Circuits), 0:40–2:30"), the `url` starts there, and the `note` says what that part explains. No record changed. A video venue is shown at the close with its link, recorded on its topic by the graph builder, shown on the Map and named on a hunt card, as any venue is. At depth `pass` the guide lists only places to ask (§6), so it lists no video.
   A video, channel or creator the learner names is their material: the tutor records it in the goal's `materials` (the scope job sees the goal record, never the conversation), and the researcher searches those first. A goal learned mostly by watching (a technique done by hand, drawing, an instrument, a sport, a program's interface) gets a video on every strand that is shown rather than said, still four at most.
3. **A playlist becomes a library.** Settings → Libraries takes a playlist link and imports it as a reference library (`docs/architecture.md` §4.27): one file per video holding what is said in it, and a course outline that lists the lectures in order. `shared/library.md` tells the planner to follow the lecture order, the tutor to teach in the lecturer's terms and notation and to name the lecture and time where a step is explained, and the coach to set problems on what the lectures cover.

**Why.**
- **Some things are better shown:** a demonstration, a technique done by hand, a derivation drawn step by step. The tutor writes text and figures; it can't show a soldering iron. The field guide already points outward (§6), and a video is one more place it points.
- **Watching feels like learning more than it is learning.** A fluent lecturer raised how much viewers expected to remember without raising what they remembered (Carpenter et al. 2013). Students taught actively learned more and felt they had learned less (Deslauriers et al. 2019). Short tests between the parts of a recorded lecture reduced mind wandering and improved learning of it (Szpunar, Khan & Schacter 2013). So a lecture the learner watched is evidence of nothing, as a hunt is (§5): sections on a course's material close on the same checks and delayed re-checks as any other, and its ideas get the same spaced review. The video does the explaining; the app keeps the asking.
- **A title is not evidence.** The researcher's rule for pages (fetch and read; a snippet supports nothing) applies to videos: it reads the transcript before it lists or cites one, and a video ranks as its maker does in the source order.

**What the text is not.**
- **Only the words.** What a video shows is not in its captions. A video that teaches through its picture reads as a thin text, and the researcher's `note` has to say when the value is in what it could not check. Reading a video never fetches or looks at a frame. For the picture there is a separate, optional tool: with a TwelveLabs key set, the agents that work out what is to be learned (the tutor while it measures, the planner and the researcher) can have a video watched by a video model (`docs/video.md`), which costs the learner money and minutes and is told to be used only when the picture is what the question needs.
- **Automatic captions mishear.** They get names and technical terms wrong (in one run, "the Burke housing Criterion" for the Barkhausen criterion) and often lack punctuation. The text says which kind of captions it holds, and a quote from automatic captions has to say so.
- **No captions, no content.** Such a video reads as its title and description, with a line saying nothing in it can be quoted. Speech is not transcribed.
- **An undocumented interface.** There is no key and no sign-in: the requests are the ones YouTube's Android app and website send (`youtube.rs`, module comment). YouTube changes them without notice. The caption links its web page hands out already return an empty body without a browser-made token, and a playlist arrives in one of two shapes. When a request stops working the tool returns an error that says so; nothing else depends on it.
- A playlist is read up to 300 videos, and libraries are imported on a desktop only (architecture §4.27).

**Not built: a clip inside the lesson.** Predict, watch two minutes in the lesson, answer a check: this is the form the evidence above favours most, and it is absent. The window's content policy allows no outside frames (`frame-src` lists the plugin views only), and whether YouTube's player runs inside WebKitGTK, WKWebView and the Android WebView as this app loads them is untested. Until then a video is a link that opens in the browser at its time.

| Alternative | For | Against |
|---|---|---|
| Leave videos as links the learner opens | Nothing to maintain | No agent can read, check or cite what a video says; the researcher recommends by title |
| YouTube Data API with the learner's own key | Documented and stable for search and playlists | A Google Cloud key per learner; about 100 searches a day by default; it refuses to download the captions of a video the key's owner can't edit, so the one part that matters is not there (third-party reports found by search on 2026-12-06; Google's pages not read) |
| Run `yt-dlp` for the captions too | Maintained against YouTube's changes | A second program to install and keep current; none on a phone. It is used for the part the app's own requests do badly, downloading a video to be watched (`docs/video.md` §6), and only when it is installed |
| Download the audio and transcribe it with the dictation services (`docs/dictation.md`) | Works without captions; better text than automatic captions | Megabytes of audio and a transcription call per video; downloading streams is what YouTube guards with the browser-made token the caption links already need **[inference]** |
| Play the video in the lesson | The learner never leaves; a check can follow a clip directly | See "Not built" |
| **Read captions through YouTube's own interface, no key** (chosen) | Works with nothing set up, on every platform the app runs on; one small module | Undocumented, so it will need repair; words only |

**Verified, and not.** Tests run against a local stand-in for YouTube (`youtube::fixtures`). Against YouTube itself, from the development machine on 2026-12-06: eight videos read through `page_fetch`, three with written captions and five with automatic ones; a link with `t=37m` started at 37:03; an unknown video returned "This video is unavailable"; one search returned ten videos; three playlists were listed, of 35 videos (the newer shape), 115 (the older shape, two pages) and 331 (cut at 300); and a playlist of seven lectures of about seventy minutes each was imported as a library in nine seconds (541 KB of text, a search over it returned time-tagged lines, and importing it again fetched nothing). Not verified: any of it with a real model. Whether a researcher reads a video before listing it, picks sensible minutes, or lists videos nobody needs is unknown, and so is whether a planner follows a course's lecture order. No playlist of several hundred videos was fetched whole, so whether YouTube refuses many requests in a row is unknown too. The playlist form was checked in headless Chromium against the mocked core only.

### Acceptance criteria
- A YouTube link given to `page_fetch` returns time-tagged text that says which kind of captions it holds; over the cap it names the link that continues; a video without captions says nothing in it can be quoted; an unavailable video returns YouTube's reason.
- The researcher has `video_search`, and its prompt has it read a video before listing it as a `reference` venue with the minutes to watch.
- A playlist link imports as a library with a course outline and one file per readable video; a video that can't be read is named with the reason; importing the link again fetches only what is new.

### Sources
Titles, authors and venues confirmed by search on 2026-12-06; what each is cited for rests on its abstract. Deslauriers et al. 2019 is in §12.
- Szpunar, K. K., Khan, N. Y., & Schacter, D. L. (2013). Interpolated memory tests reduce mind wandering and improve learning of online lectures. *PNAS*, 110(16). https://doi.org/10.1073/pnas.1221764110
- Carpenter, S. K., Wilford, M. M., Kornell, N., & Mullaney, K. M. (2013). Appearances can be deceiving: instructor fluency increases perceptions of learning without increasing actual learning. *Psychonomic Bulletin & Review*, 20(6). https://pubmed.ncbi.nlm.nih.gov/23645413

## 16. Question formats per agent, card decks and drawing questions (2026-12-06)

**Before.** The tutor asked free-recall and one-answer multiple-choice questions (`question_ask`), and questions answered in a plugin's view. The coach wrote disguised problems of three types (`standard`, `critique`, `design`). A scratch-pad drawing could ride with an answer, ungraded as a drawing. `docs/architecture.md` §4.12 allowed multiple choice "for discrimination and quick mobile review"; the second use was never built.

**Now.** Three formats are added and the rest of a list of candidates is decided, each for the tutor and the coach separately. The table of every format, with its verdict per agent, is in `docs/architecture.md` §4.12; this section holds the reasons, the limits and the sources.

1. **`multi` (tutor only).** A multiple-choice question where several options can be right and each is judged on its own. Graded by code against the committed set.
2. **A card deck (coach only).** Practice format `cards`: 5 to 20 cards, each a cue and a short typed answer, on the ideas FSRS says are fading. Graded against the committed back, by code where the answer matches and by the coach where it does not.
3. **`draw` (tutor and coach).** The answer is a drawing on the scratch pad: from scratch, on a figure the tutor made, or on a real picture from the web that the tutor or the coach looked at and chose (added 2026-12-07, "`draw` on a real picture" below). The agent commits a rubric with the question and marks each criterion from the picture; code derives the verdict. Offered only when the role's model is not known to lack vision and this screen has a pad that can be drawn on.

### Why the two agents differ

A question does one of two jobs here.

- **The tutor's check is evidence that an idea just taught took.** It has to make the learner use the idea in a case not shown (`shared/questions.md`, "Why, and what it looks like"). Asking the fact back minutes after teaching it shows that the learner can still read it off the screen or out of short-term memory **[inference]**. Retrieval practice with fact questions raised later fact-test scores and did not raise higher-order scores; higher-order questions did (Agarwal 2019). Across 192 effects, practice testing transferred on average (d = 0.40), most to application and inference questions and least to rearranged items, and the estimate fell to about none where the practice had no elaborated retrieval, no matching response and low initial success (Pan & Rickard 2018).
- **The coach maintains and extends what the learner holds.** That has two parts with different costs. Making an idea come to mind in a situation that does not name it needs a disguised problem (three to five model calls, §4.11). Keeping the statement of the idea retrievable needs only a cue and a recall at the right interval: students who recalled items to criterion and relearned them in later, spaced sessions retained far more months later, at a small cost in practice trials (Rawson & Dunlosky 2011).

So a card is right for the coach and wrong for the tutor, and the options of a multiple-choice question are right for the tutor (the look-alikes were just taught and have to be told apart) and wrong for the coach (a list of options names the candidate ideas, and naming is what practice withholds **[inference]**). The owner's expectation, flashcards for the coach and none for the tutor, is what the evidence read here supports.

Two more formats fall the same way and were already built that way: a **faded worked example** helps a novice and stops helping an experienced learner (Kalyuga et al. 2003), so it is the tutor's (procedure mode); **finding the error** in a worked solution helped learners with good prior knowledge and hurt those without (Große & Renkl 2007), so it is the coach's `critique` type and comes late in the tutor's sections.

### `multi`: several right options

- **Why.** In a crossover study, nearly half of the students who chose the right option of a multiple-choice question held a wrong view of at least one other option; asking for a true/false judgement on every option showed it (Couch et al. 2018). A one-answer question passes on a blind guess one time in four with four options; an exact match on four independent judgements passes one time in sixteen.
- **Grading, by code.** The tutor commits every right option in `answers`. All right options chosen and no wrong one is `correct`. Only right options chosen, with at least one missed, is `partial`. Any wrong option chosen is `wrong`: endorsing a false statement is the sign of a misconception, an omission may be caution. The result tells the tutor which options were missed and which were wrongly chosen. The outcome's layer is `discrimination`, its grader `committed`.
- **Limits.** The options are written by a model: the construction rule of §4.12 (each wrong option is what one misconception would give) is prompt text, not code. Reading wrong options can teach them (Roediger & Marsh 2005); the explanation after the answer is the countermeasure, and its effect is not measured here.

### The card deck

- **What a card is.** A front that asks for one thing from memory (a definition, a formula, a name, a value, what a rule says) and a back of at most a line. It names its idea: cue distance 0, no disguise, no checker job.
- **Which ideas.** The scheduler's existing per-node classes, each idea once (§4.13). No deck is stored and the coach writes the cards fresh each time, so the cue's wording varies while the fact is the same. Ideas of kind `perceptual` get no card: what they hold is recognised by looking.
- **Grading without self-grading.** §4.12 rejects self-grading, and the evidence is specific to this case: students typed definitions from memory and then judged their own answers; those who judged too generously stopped practising early and retained less two days later (Dunlosky & Rawson 2012). Letting learners drop cards they believed they knew lowered learning (Kornell & Bjork 2008). Recall in the head with a reveal is weaker still: typed recall of definitions beat it (pooled d = 0.43, Tauber et al. 2018). So the answer is typed and locked, then the back is shown. Code compares the answer with the back and the accepted variants, ignoring case, runs of spaces, sentence punctuation at the end and a pair of quotes around the whole answer: a match is `correct`. Nothing else is ignored, because a sign, a percent sign or a prime changes what an answer says and code may only confirm. Code never marks an answer wrong. Every unmatched answer goes to the coach once, at the end of the deck, and the coach judges it strictly against the back it committed. "I don't know" is `dontknow`, by code.
- **Cost.** One model call to write a deck and at most one to judge it. A deck in which every answer matches or is given up costs one call.
- **On a phone.** One card on screen, a one-line field, no scratch pad, no long reading. This is the "quick mobile review" §4.12 named, kept as recall instead of recognition: with feedback, short-answer practice gave better retention than multiple-choice practice (Kang et al. 2007). The advantage is not unconditional: it appeared when the short answers could mostly be retrieved (Smith & Karpicke 2014), which is the case for ideas already taught **[inference]**.
- **What a card does not show.** A card success shows the `recall` layer and nothing else, never marks an idea as practised, and carries no confidence, so it never rates Easy and never enters the calibration summary (§7).
- **Limits.** A card's fact comes from the coach's reading of the graph node; nothing checks the back against a source. The match by code accepts exactly what the coach listed; a correct answer in other words waits for the coach, whose judgement of a short answer is itself unmeasured here. A missed card is not asked again in the same deck (§4.13).

### `draw`: the answer is a drawing

- **Why draw.** Across 53 studies, directed drawing during learning improved factual, inferential and transfer outcomes (g = 0.85, 0.44, 0.22; Cromley et al. 2020). A review found drawing consistently better than reading alone or text-focused strategies, and mixed against being shown the picture, depending on the guidance given: a partly provided picture and comparison with a correct one are the supports studied (Fiorella & Zhang 2018). Drawing a word made it better recalled than writing it (Wammes et al. 2016). In this harness the tutor can supply both supports: a figure under the strokes, and feedback on each criterion.
- **Commit first.** `question_ask` with `format: "draw"` (the tutor) and `problem_commit` with `type: "draw"` (the coach) are refused without a rubric of two to six criteria, at least one essential. The rubric is in the call, so it is in the log before the learner sees the question. At grading, `verdict_record` (tutor) or `problem_conclude` (coach) must carry one mark per committed criterion id, no more and no fewer: `met`, `partly` or `missing`, and for `met` and `partly` what in the drawing earns it (`seen`). Code derives the verdict: every essential criterion `met` is `correct`; no essential criterion `met` or `partly` is `wrong`; anything else is `partial`. A verdict that disagrees with the marks is refused. The score is the share of criteria met (a `partly` counts half).
- **Recorded.** One `Outcome` like any graded question, with `grader: "vision"` and `score` (0–100). Layer `recall` for the tutor's question; the problem's own layer for the coach's.
- **The learner sees** the verdict, each criterion with its mark and what the model says it saw, and the explanation. Showing `seen` is deliberate: it is how a learner catches a misread drawing, and they can say so in the conversation; a later verdict on the same question replaces the earlier one in the session's checks (§4.8).
- **When it is offered.** Two conditions, both checked by code at every turn; when either fails, the `draw` value, its fields and its prompt text are absent from that agent's tools and prompt.
  - *The model.* The role's model is not known to lack vision. The catalog gives `Some(true)`, `Some(false)` or nothing per model (`Harness::role_vision`); everywhere in the harness only a known `false` withholds images (`role_vision(..) != Some(false)`), and the drawing question follows that. So a model whose vision is unknown is offered the format. If it cannot in fact see, it receives the picture and cannot read it; nothing detects that.
  - *The screen.* The UI tells the core whether this screen has a scratch pad that can be drawn on (`set_scratch_pad`): the window is at least 600 × 480 px (the pad's own rule, `docs/ui-design.md` §7.2.19), and the screen is not one that only a finger reaches while fingers pan the pad. A screen is finger-only when the webview reports a touch screen and no fine pointer, no pen was ever seen on this device, and Settings → Pen does not let a finger draw. A webview that reports no pointer at all counts as drawable. Until the UI has reported, the core assumes no pad. A phone-sized window has no pad and gets no drawing question.
  - A drawing question asked on one device can be opened on another with no pad. The card then says so; "I don't know" still works.
  - When the pad goes away between a drawing question and its verdict, no new drawing can be asked for, and the grading call keeps its `criteria` field until that drawing is graded. The agent then grades without the prompt's drawing block, from the tool's description alone. Not exercised with a real model.
- **An empty drawing cannot be an answer.** The pad refuses to send a board with no strokes, the card refuses to submit without a drawing, and the core refuses a `draw` answer with no picture. "I don't know" needs none.
- **The coach's version** is a one-at-a-time problem only, drawn from scratch or on a web image the coach chose (`figure`, below). In a set or an exam paper the grading happens once, at the end, with no exchange in which the learner can contest a misread drawing, so `type: "draw"` is not offered there. The coach may conclude a `draw` problem as correct, partial or wrong only after a submission that carried a picture.

**What a vision model can and cannot judge in a sketch.** None of this is measured in this harness: no real model has graded a real drawing through this path (`docs/unimplemented.md` §1).
- On SketchJudge, 1,015 hand-drawn answers to geometry, physics, chart and flowchart questions, the best of sixteen models agreed with expert correct/incorrect labels on 78% and non-expert people on 83%; open models ranged from 53% to 69%, and a coin gives 50% (Su et al. 2026). GPT-4V scored student-drawn science models at three levels with 51% accuracy, and 26% on the drawings experts rated best (Lee & Zhai 2023). Both are other people's tasks and models; neither is a measurement of this grader.
- In that benchmark, errors tied to a visible local feature (a wrong connection, a missing step, a wrong chart type) were found most reliably. Errors of scale, of overall strategy and of omission were found least reliably, and small label mistakes were among the subtle ones. Giving the model a reference raised agreement for most models; asking it to reason step by step lowered it.
- So the prompts tell the agent to write criteria a rough sketch can carry and a look can settle: which parts are present, what connects to what, which way an arrow points, the shape of a curve and where it crosses an axis. They tell it not to grade exact scale, proportions, neatness or small handwriting, to mark `missing` only what is absent, and to ask for a part to be redrawn larger instead of guessing at it.
- The picture sent is the pad's export: dark ink on white, at most 1,568 px on its long side, the writing at about the size it had on the learner's screen (`docs/ui-design.md` §7.2.19). Writing smaller than that is not enlarged.
- The verdict is derived by code from the model's marks, so code guarantees only that the verdict follows from the marks and that the criteria were fixed first. Whether each mark is right is the model's reading.

### A real picture, to look at or to draw on: web image search (2026-12-07)

**Before.** A drawing question could lie on a figure only if the tutor made that figure with a plugin (a circuit, a plot). The coach's drawing problem had no figure. A real picture (a photograph, a scan, a published diagram) reached a lesson only through the `live-search` plugin, which the learner had to switch on, which only the tutor has, and which shows a grid of up to six small images that the model itself never saw.

**Now.** The tutor and the coach each have two more tools, and their prompts say when to use them: when a question or a problem is about something the learner has to see as it is. The picture is there to be looked at, or, where a drawing can be asked for, to have something found, marked, labelled or corrected on it.

1. **`image_search { query }`** finds up to four candidates and returns them to the model alone. Each candidate is its picture, sent as an image block after the tool result at no more than 512 px on its longer side, and three lines of text: the caption, the source page and the credit, as the source reports them. The learner is shown nothing: the search writes no artifact, and its tool ops hold text only.
2. **`image_show { image, hideCaption? }`** takes the id of one candidate and makes it a figure of the session. The figure is an ordinary artifact. Its fallback SVG embeds the image as a `data:` URI (at most 232 KiB, at most 1,024 px on its longer side) on a white ground and prints the source's caption and the credit line under it, so nothing is fetched when the figure is shown again and it syncs with the session like any artifact. The model is then sent the picture as the learner has it. Showing the same image the same way again returns the figure that exists.
3. **`figure`.** The artifact id goes into `question_ask { format: "draw", figure }` (the tutor, as for a figure it made) or into `problem_commit { type: "draw", figure }` (the coach, new). The app shows a problem's figure under its statement. In both cases the scratch pad opens with the image under the strokes, and the picture sent back holds the image and the strokes.

**Why the agent sees the image before the learner does.** A criterion about a picture ("the mitral valve is circled") names a place in that picture. A caption says what a picture is of. It does not say where a part is, whether the part can be seen at all, or whether the picture prints its own labels and so gives the answer away. So a search hands the pictures to the agent and shows the learner nothing, and the agent gets the chosen picture again at the size the learner gets. The prompt rules that go with it: choose a picture in which what you will ask about is clearly visible; write criteria only about what you can see in the picture you chose, never from its caption alone; take the image's name and labels from its source's caption, not from how it looks; say whose picture it is; set `hideCaption` when the caption would give the answer away. These are prompt text. No code checks that a criterion refers to something visible.

**The gate.** The two tools and their prompt text come from one value, `Harness::images_available()`: the Tutor model is not known to lack vision, because choosing a picture takes looking at the candidates. The tutor has them while it measures or teaches, the coach in every format but a card deck (a card is a line of text). No scratch pad is needed. When the tools were first built on 2026-12-07 they were tied to the drawing format; that left an agent on a phone, or a coach in a set or an exam paper, with no way to show a picture except the plugin's grid, which the learner sees before the agent has chosen anything and whose captions can give an answer away. The split was made the same day. `figure`, on the tutor's question and the coach's problem, still follows `draw` (a pad on this screen as well; for the coach a one-at-a-time session), and `draw` is never set without `images`. The planner, the researcher and every job have neither tool. The `live-search` plugin keeps its grid for the tutor, for browsing and comparing; it shares its search and download code with the core (`crates/harness/src/images.rs`).

**Bounds and what a search costs.**
- Four candidates per search. Two searches per agent turn, failed ones included; the count starts again with the next turn.
- One search is one request to the search service and up to eight image downloads (twice the candidates, so that a dead link does not empty the result). With Brave the original image is tried first and its thumbnail after a failure, so up to sixteen. Every download goes through the URL guard (no loopback, private or metadata address, on every redirect), stops at 4 MiB, and is kept only if its bytes are a PNG, JPEG, GIF or WebP.
- To the model: up to four pictures of at most 512 px per search, and the chosen picture at up to 1,024 px. At the rate `docs/ui-design.md` §7.2.19 uses for Claude (one token per 28 × 28 px) a square candidate is about 330 tokens and a square chosen picture about 1,340; no request was measured **[inference]**. They are sent with every request until the section they were looked at in is done (the tutor) or until the conversation is compacted (the coach), under the rules of a learner's drawing.
- To the session log: each shown image adds up to 232 KiB, which syncs. A search adds text only.
- A search that ends with nothing to look at is a tool error that names the cause (no results, or each download and why it failed) and says what to try: other words, or going on without an image.

**Where candidates live between the search and the choice.** In the app's memory, the last 24, each under an id made from a hash of its bytes. Nothing a search found is written to the data repo, so pictures the learner never saw are not stored and not synced. The cost is that candidates do not outlive the process:
- *The same conversation, replayed.* The search result lists its candidate ids; each request rebuilds the picture blocks from memory. A candidate that has aged out is replaced by a line that says it is no longer held.
- *The app restarts between the search and the choice*, or *the session is opened on another device.* The candidates are gone. The replay says so for each, and `image_show` refuses the id with the reason and tells the agent to search again. The agent cannot show a picture it was not sent, because an id names exact bytes.
- *The chosen image* is in the artifact, which is in the session log, so it is there after a restart and on every device, and the agent is sent it from there.

| Alternative | For | Against |
|---|---|---|
| Give both agents the `live-search` plugin's image grid | Built | The learner sees every image, captions included, before the agent has chosen any (when this was decided the model got captions only; since 2026-12-07 it is sent the grid's images after the call, `docs/plugins.md` §12). Up to six images share one figure's bytes, each at most 360 px: too small to draw on. The coach had the grid for part of 2026-12-07 and lost it when these two tools stopped needing a drawing |
| One tool that searches and shows its first hit | One call | The agent has not looked at what it shows; a first hit can be the wrong view, or print the answer |
| The choice as a field: `figure` takes a candidate id | One call fewer | `figure` would mean two things. The image could not be shown in the lesson before the question. The rubric would be committed in the same call that first puts the picture at the learner's size in front of anyone |
| **Two tools: the search returns candidates to the model, `image_show` makes one an artifact** (chosen) | The agent looks first; the result is an ordinary artifact, so `figure`, placement and sync need nothing new | One more tool call, and the pictures in the context |
| Candidates written to the data repo | They survive a restart and reach other devices | Up to four images per search committed to a synced git history, most of them never shown; needs cleanup |
| Candidates in a cache folder on this device | They survive a restart | Pictures the learner never saw, on disk; eviction and cleanup to write; still absent on another device |
| Keep only the link and download again at `image_show` | Nothing is held | The picture behind a link can change between the look and the choice, so the learner could get one the agent never saw; a second download |
| **Candidates in memory, keyed by a hash of their bytes** (chosen) | Nothing unseen is stored or synced; a stale id is refused and can never show another picture | Lost on restart and on another device: the agent is told and searches again |

**Limits.**
- **Licences and credit are whatever the service reports, and nothing checks them.** Wikimedia Commons gives an author and a licence name. Brave gives the name of the site and no licence. The figure prints that line and links the source page. Whether an image may be shown under its licence is not decided by code.
- **Services.** In order, the first with results: Brave image search and Google image search through serper.dev (each with the key saved in Settings → Learning → Search, else `BRAVE_API_KEY` / `SERPER_API_KEY`; Pinterest and any site Google indexes, `site:` works), Openverse (keyless; openly licensed photographs from Flickr and others, the modern-photograph source when no key is set), Wikimedia Commons (keyless; thumbnails asked for at 1,024 px wide; mostly museum objects and old prints). Brave's thumbnail has one small size, so the original is downloaded when it is under 4 MiB and its host allows it. DuckDuckGo and Bing image pages block or throttle Rust clients, so they are not used.
- **Captions come from the source and can be wrong.** A file name stands in when Commons has no description.
- **A picture can print its own labels.** Only the agent's look and `hideCaption` stand between a labelled diagram and a "label this" question.
- A GIF or WebP is kept only when it fits as it is; it is not resized. A transparent PNG that has to be re-encoded is put on white.
- A figure from a finished section replays as a line of text, so a tutor that asks a drawing question on it in a later section writes the rubric without seeing it. The line says the picture was not sent.
- The planner, which reads the tutor's conversation, is sent the chosen figure as it is sent any picture of an open section, and a line per candidate.
- A search's text result (the captions and source pages of all its candidates) is a tool op of the session. In a Learn session the UI is sent tool ops whole and draws nothing for this one; in Practice their contents are blanked before they leave the core. No picture is in either.
- `image_show` is not counted or capped: a model that shows several candidates in a row adds a figure, and up to 232 KiB, for each.
- **Nothing here is verified with a real model.** No vision model looked at a candidate or graded strokes on an image (`docs/unimplemented.md` §1). The scripted tests show that the pictures are in the request and that the figure holds the chosen bytes.
- **Against Wikimedia Commons itself** (2026-12-07, the development machine, from the search code and not through a tool call): "human heart anatomy diagram" returned four images in 6.4 s, each 89 to 125 KiB as embedded, with captions and credits such as "Tvanbr, Public domain"; "common-emitter amplifier circuit" returned three in 11.6 s; a nonsense query returned "no results" in 0.9 s. No download failed. Brave was not called: no key was at hand.
- The picture sent back was checked to hold the image in Chromium (the UI check) and, once by hand, in WebKitGTK 2.54.1. It was not checked in the macOS, iOS or Android webviews.

### Built

Built on 2026-12-06 as specified above; the code map and the old-data rules are in `docs/architecture.md` §4.12 and §4.13 ("Built (2026-12-06)"), the screens in `docs/ui-design.md` (§7.2.4 the question block, §7.2.19 the scratch pad, §7.3 the Practice session, §11b the commands). Details the code settled:
- A drawing given up on is not recorded as graded by vision: nothing was looked at.
- A deck may be ended with cards unanswered; those cards get no outcome. A deck never runs the closing calibration turn.
- A card answer is at most 500 characters.
- The coach is reminded twice when it owes a deck, or a deck's grading, and replies without the call; then the turn fails with a message and can be resumed.
- Web images (2026-12-07): `image_search` and `image_show` are core tools in `crates/harness/src/images.rs`, which also holds the search, download and embedding code the `live-search` and `image-set` plugins use. The code map is in `docs/architecture.md` §4.12 ("Built (2026-12-07)").

### Decided against

Each with its reason in the §4.12 table: answer-until-correct, cloze deletion as its own format, true/false with justification, ordering, matching, teach-back, and numeric answers compared by code. Confidence weighting, self-explanation, faded worked examples, error-spotting, label-the-diagram and derivations with a rubric need no new format: the harness has them under other names.

Two items of the card deck are also decided against: a second pass over missed cards in the same deck, and stored cards with their own memory state (§4.13).

### Acceptance criteria
- The tutor's tools and prompt never hold the card tools (`cards_commit`, `cards_grade`) or their instructions; the coach's never hold `question_ask` or the `multi` instructions. In a card deck the coach has the card tools and not `problem_commit`; in every other format the reverse.
- With a Tutor model known to lack vision, or before the UI has reported a pad, `draw` is absent from `question_ask`, `verdict_record`, `problem_commit` and `problem_conclude` and from both prompts; with both present it is there, for the coach only in a one-at-a-time session.
- A `draw` question without a rubric is refused before the learner sees it; an answer without a picture is refused; a verdict whose marks do not cover the committed criteria exactly, or which disagrees with them, is refused; the accepted verdict appends an outcome with `grader: "vision"` and a score.
- A card whose typed answer matches the back concludes as `correct` with no model call; an unmatched answer is never concluded by code; the back is not in anything the UI receives before the card is answered; a card outcome leaves its idea `unpractised`.
- Sessions and outcome logs written before this change load unchanged.
- `image_search` and `image_show` are in the tutor's (measure, teach) and the coach's tools and prompt exactly when the model is not known to lack vision, with or without a pad, in a one-at-a-time session, a set and an exam paper; never in a card deck or any other agent's. `figure` is there exactly when `draw` is.
- An `image_search` puts the candidate pictures into the model's next request and writes no artifact; no picture is in the session log or in anything the UI is sent until `image_show`.
- `image_show` makes one artifact whose fallback SVG embeds the chosen image and prints its credit; an id the app does not hold is refused with the reason; the artifact is accepted as the `figure` of a tutor's drawing question and of a coach's drawing problem.
- A third search in one turn is refused; a search with no usable result is an error that says why.
- A practice log written before `figure` existed loads; its drawing problems have no figure.

### Sources
Read on 2026-12-06. What each is cited for rests on its abstract, except Su et al. 2026, whose results section was read. Kalyuga et al. 2003, Große & Renkl 2007, Bisra et al. 2018, Pan & Rickard 2018, Kang et al. 2007 and Agarwal 2019 are also in §12.
- Agarwal, P. K. (2019). Retrieval practice & Bloom's taxonomy: Do students need fact knowledge before higher order learning? *Journal of Educational Psychology*, 111(2). https://doi.org/10.1037/edu0000282
- Brabec, J. A., Pan, S. C., Bjork, E. L., & Bjork, R. A. (2021). True–false testing on trial: Guilty as charged or falsely accused? *Educational Psychology Review*, 33. https://doi.org/10.1007/s10648-020-09546-w
- Butterfield, B., & Metcalfe, J. (2001). Errors committed with high confidence are hypercorrected. *Journal of Experimental Psychology: Learning, Memory, and Cognition*, 27(6). https://doi.org/10.1037/0278-7393.27.6.1491
- Couch, B. A., Hubbard, J. K., & Brassil, C. E. (2018). Multiple–true–false questions reveal the limits of the multiple–choice format for detecting students with incomplete understandings. *BioScience*, 68(6). https://doi.org/10.1093/biosci/biy037
- Cromley, J. G., Du, Y., & Dane, A. P. (2020). Drawing-to-learn: Does meta-analysis show differences between technology-based drawing and paper-and-pencil drawing? *Journal of Science Education and Technology*, 29. https://doi.org/10.1007/s10956-019-09807-6
- Dunlosky, J., & Rawson, K. A. (2012). Overconfidence produces underachievement: Inaccurate self evaluations undermine students' learning and retention. *Learning and Instruction*, 22(4). https://doi.org/10.1016/j.learninstruc.2011.08.003
- Epstein, M. L., Lazarus, A. D., Calvano, T. B., Matthews, K. A., Hendel, R. A., Epstein, B. B., & Brosvic, G. M. (2002). Immediate feedback assessment technique promotes learning and corrects inaccurate first responses. *The Psychological Record*, 52. https://doi.org/10.1007/BF03395423
- Ericson, B. J., Margulieux, L. E., & Rick, J. (2017). Solving Parsons problems versus fixing and writing code. *Koli Calling '17*. https://doi.org/10.1145/3141880.3141895
- Fiorella, L., & Zhang, Q. (2018). Drawing boundary conditions for learning by drawing. *Educational Psychology Review*, 30. https://doi.org/10.1007/s10648-018-9444-8
- Große, C. S., & Renkl, A. (2007). Finding and fixing errors in worked examples: Can this foster learning outcomes? *Learning and Instruction*, 17(6). https://doi.org/10.1016/j.learninstruc.2007.09.008
- Hinze, S. R., & Wiley, J. (2011). Testing the limits of testing effects using completion tests. *Memory*, 19(3). https://doi.org/10.1080/09658211.2011.560121
- Kalyuga, S., Ayres, P., Chandler, P., & Sweller, J. (2003). The expertise reversal effect. *Educational Psychologist*, 38(1). https://doi.org/10.1207/S15326985EP3801_4
- Kang, S. H. K., McDermott, K. B., & Roediger, H. L. (2007). Test format and corrective feedback modify the effect of testing on long-term retention. *European Journal of Cognitive Psychology*, 19(4–5). https://doi.org/10.1080/09541440601056620
- Koh, A. W. L., Lee, S. C., & Lim, S. W. H. (2018). The learning benefits of teaching: A retrieval practice hypothesis. *Applied Cognitive Psychology*, 32(3). https://doi.org/10.1002/acp.3410
- Kornell, N., & Bjork, R. A. (2008). Optimising self-regulated study: The benefits—and costs—of dropping flashcards. *Memory*, 16(2). https://doi.org/10.1080/09658210701763899
- Lee, G.-G., & Zhai, X. (2023). NERIF: GPT-4V for automatic scoring of drawn models. arXiv:2311.12990. https://arxiv.org/abs/2311.12990
- Pan, S. C., & Rickard, T. C. (2018). Transfer of test-enhanced learning: Meta-analytic review and synthesis. *Psychological Bulletin*, 144(7). https://doi.org/10.1037/bul0000151
- Rawson, K. A., & Dunlosky, J. (2011). Optimizing schedules of retrieval practice for durable and efficient learning: How much is enough? *Journal of Experimental Psychology: General*, 140(3). https://doi.org/10.1037/a0023956
- Roediger, H. L., & Marsh, E. J. (2005). The positive and negative consequences of multiple-choice testing. *Journal of Experimental Psychology: Learning, Memory, and Cognition*, 31(5). https://doi.org/10.1037/0278-7393.31.5.1155
- Smith, M. A., & Karpicke, J. D. (2014). Retrieval practice with short-answer, multiple-choice, and hybrid tests. *Memory*, 22(7). https://doi.org/10.1080/09658211.2013.831454
- Su, Y., Wang, M., Zhong, Y., Li, G., Li, S., Feng, Y., & Huang, H. (2026). SketchJudge: A diagnostic benchmark for grading hand-drawn diagrams with multimodal large language models. arXiv:2601.06944. https://arxiv.org/abs/2601.06944
- Tauber, S. K., Witherby, A. E., Dunlosky, J., Rawson, K. A., Putnam, A. L., & Roediger, H. L. (2018). Does covert retrieval benefit learning of key-term definitions? *Journal of Applied Research in Memory and Cognition*, 7(1). https://doi.org/10.1016/j.jarmac.2016.10.004
- Wammes, J. D., Meade, M. E., & Fernandes, M. A. (2016). The drawing effect: Evidence for reliable and robust memory benefits in free recall. *Quarterly Journal of Experimental Psychology*, 69(9). https://doi.org/10.1080/17470218.2015.1094494
