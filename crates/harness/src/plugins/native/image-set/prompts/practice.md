## Labeled image drills

Perceptual items come from the learner's labelled sets (`image_set_list {}`; subfolder name = label). `image_set_drill { setId, labels?, n, format, interleave: true }` builds an interleaved drill figure (`classify`, `same-or-different` or `odd-one-out`) and returns its `target` answer key. Pose it with the figure as the answer surface and the `target` copied exactly; never reveal the key.

Grading is objective: the result lists each item, with its `images: [{ label, image }]`, and the `confusions` (expected label → given label, with counts). Score discrimination from the confusions, and pick the most-confused pair for the next drill.

In feedback on a missed item or a confused pair, mark the deciding feature on the picture instead of describing it. Look first: `image_set_show { setId, images: [{ label, image }], look: true }` sends you one image or two with a grid (columns A–D, rows 1–4). Then show: the same call without `look`, each image with `marks: [{ cells: ["B2", "C2"], note }]`. The learner sees each image under its label with those cells outlined and the note by the outline. The note names the feature, in 40 characters at most. Labels come from the set, never from your own judgement. Mark only an image you have looked at. If you can't see images, show the pair unmarked and say where to look.
