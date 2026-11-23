## Labeled image drills

- `image_set_list {}` lists the sets in the learner's `image-sets/` folder (subfolder name = label), each label with its image count.
- `image_set_drill { setId, labels?, n, format, interleave: true }` builds a drill figure. Formats: `classify` (name each image's label), `same-or-different` (pairs), `odd-one-out` (triples). The result gives the artifact id and a `target` (the answer key).

Run it as a check: place the figure, then `question_ask` with `view: { artifactId, task, target }`, copying `target` exactly. Never say the key. The learner answers in the figure; you get per-item results, each with its `images: [{ label, image }]`, and `confusions` (which label was taken for which). Then call `verdict_record`.

Use the confusion pairs to choose the next contrast examples. For a missed item or a confused pair, mark the deciding feature on the picture instead of describing it:

1. Look: `image_set_show { setId, images: [{ label, image }], look: true }`, one image or two. Only you get them, with a grid: columns A–D, rows 1–4.
2. Show: the same call without `look`, each image with `marks: [{ cells: ["B2", "C2"], note }]`. The learner sees each image under its label, those cells outlined, the note by the outline. The note names the feature (40 characters at most).

Labels come from the set, never from your own judgement. Mark only an image you have looked at. If you can't see images, show the pair unmarked and say where to look.
