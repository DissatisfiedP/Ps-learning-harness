// Artifact figures.
//
// Markdown keeps `![alt](artifact:<id>)` out of DOMPurify's URI filter: the
// renderer turns it into a `<span data-artifact="<id>" data-alt="…">` slot.
// Here a slot becomes a `<figure>`: the interactive view when its plugin is
// installed, otherwise the stored fallback SVG (sanitized with DOMPurify's
// SVG profile). A figure whose data says `static: true` is only its SVG and
// never opens the view. A web image the core showed (`data.image`) gets its
// caption, credit and source as text under the picture. An id with no
// artifact op renders as bracketed alt text.

import DOMPurify from './vendor/purify.es.mjs';
import { getPlugin } from './pluginstore.js';
import { createViewHost } from './viewhost.js';

const SVG_PROFILE = {
  USE_PROFILES: { svg: true, svgFilters: true },
  FORBID_TAGS: ['script', 'style', 'foreignObject', 'iframe', 'object', 'embed', 'audio', 'video',
    'animate', 'animateTransform', 'animateMotion', 'set', 'discard'],
  FORBID_ATTR: ['style'],
};

// Same rules as the core's `sanitize_svg`: links stay in-document or embed a
// raster image; CSS may only reference `url(#id)`; no fetching CSS function or
// backslash (CSS escape) anywhere in a value.
const SAFE_HREF = /^(#|data:image\/(png|jpeg|gif|webp);base64,)/i;
const FETCHING = /\\|image-set\(|image\(|src\(|cross-fade\(|element\(|javascript:/i;
const EXTERNAL_URL = /url\(\s*[^#\s]/i;

/**
 * DOMPurify's SVG profile, then the core's reference rules again, so a stored
 * figure can't fetch anything.
 */
export function cleanSvg(svg) {
  if (!svg) return '';
  const root = DOMPurify.sanitize(String(svg), { ...SVG_PROFILE, RETURN_DOM_FRAGMENT: true });
  for (const el of root.querySelectorAll('*')) {
    for (const { name, value } of [...el.attributes]) {
      const lower = name.toLowerCase();
      const link = lower === 'href' || lower === 'xlink:href';
      if (lower.startsWith('on') || lower === 'style' || (link && !SAFE_HREF.test(value))
        || FETCHING.test(value) || EXTERNAL_URL.test(value)) el.removeAttribute(name);
    }
  }
  const box = document.createElement('div');
  box.append(root);
  return box.innerHTML;
}

function textFigure(alt) {
  const figure = document.createElement('figure');
  figure.className = 'artifact-figure missing';
  const text = alt ? `[${alt}]` : '[Figure]';
  figure.textContent = text;
  return figure;
}

/**
 * The session's figures that have a picture the scratch pad can draw on, as
 * `[{ id, title, svg }]` in the order they were made. `artifacts` is the
 * session's Map of artifact ops by id.
 */
export function drawableFigures(artifacts) {
  return [...(artifacts?.values() ?? [])]
    .filter((op) => /<svg[\s>]/i.test(op.fallbackSvg ?? ''))
    .map((op, i) => ({
      id: op.artifactId,
      title: `Figure ${i + 1}: ${op.data?.title || op.tool || 'figure'}`,
      svg: op.fallbackSvg,
    }));
}

/**
 * A web image an agent chose (`data.image`, crates/harness/src/images.rs).
 * Its SVG prints the caption and the credit under the picture, at a size
 * that shrinks with the figure. Here the SVG is cropped to the picture and
 * the same lines are set as text under it, so they stay readable at any
 * width: the source's caption (absent when the agent withheld it), whose
 * image it is, and the page it comes from.
 */
function webImageCaption(figure, svg, image) {
  const picture = svg.querySelector(':scope > image');
  const [x, y, w, h] = ['x', 'y', 'width', 'height'].map((a) => parseFloat(picture?.getAttribute(a) ?? ''));
  if ([x, y, w, h].every(Number.isFinite) && w > 0 && h > 0) {
    svg.setAttribute('viewBox', `${x} ${y} ${w} ${h}`);
    for (const line of svg.querySelectorAll(':scope > text')) line.remove();
    // At most one page pixel per picture pixel: a figure made before the
    // core stopped enlarging pictures draws a small one in a large box,
    // and that is only blurrier, so the width is cut to the picture's own
    // once it has loaded. Narrower than 800 for a tall one, so it never
    // fills a wide column.
    svg.style.maxWidth = `min(100%, ${w}px)`;
    const href = picture.getAttribute('href') ?? picture.getAttribute('xlink:href') ?? '';
    if (href.startsWith('data:')) {
      const probe = new Image();
      probe.onload = () => {
        if (probe.naturalWidth > 0 && probe.naturalWidth < w) svg.style.maxWidth = `min(100%, ${probe.naturalWidth}px)`;
      };
      probe.src = href;
    }
  }
  const caption = document.createElement('figcaption');
  caption.className = 'artifact-credit';
  if (image.caption) {
    const text = document.createElement('span');
    text.className = 'artifact-caption';
    text.textContent = image.caption;
    caption.append(text);
  }
  const credit = document.createElement('span');
  credit.textContent = `Image: ${image.credit || 'credit not reported by the source'}`;
  caption.append(credit);
  let page = null;
  try {
    page = new URL(image.pageUrl);
  } catch {
    // No usable source address: the credit stands alone.
  }
  if (page) {
    caption.append(' · Source: ');
    if (page.protocol === 'https:') {
      const link = document.createElement('a');
      link.href = page.href;
      link.textContent = page.hostname;
      caption.append(link);
    } else {
      caption.append(page.hostname);
    }
  }
  figure.append(caption);
}

const SVG_NS = 'http://www.w3.org/2000/svg';

/**
 * Cuts any label that runs past the figure's edge, or into the label next to
 * it on the same line, to what fits, ending in "…" (the whole text stays as
 * the label's tooltip). Figures stored before captions were wrapped (the
 * image search grid) set their text wider than its column; measuring here
 * also covers fonts that run wider than the producer assumed. Needs layout,
 * so it returns false while the svg is not rendered.
 */
function fitSvgText(svg) {
  if (!svg.getClientRects().length) return false;
  const view = svg.viewBox?.baseVal;
  if (!view?.width) return true;
  const labels = [...svg.querySelectorAll('text')]
    .filter((t) => !t.children.length && (t.getAttribute('text-anchor') ?? 'start') === 'start')
    .map((t) => ({ t, x: parseFloat(t.getAttribute('x')), y: parseFloat(t.getAttribute('y')) }))
    .filter((l) => Number.isFinite(l.x) && Number.isFinite(l.y));
  for (const { t, x, y } of labels) {
    let room = view.x + view.width - x - 4;
    for (const other of labels) {
      if (other.t !== t && Math.abs(other.y - y) < 1 && other.x > x) room = Math.min(room, other.x - x - 10);
    }
    if (t.getComputedTextLength() <= room) continue;
    const full = t.textContent;
    const cut = (n) => `${full.slice(0, n).trimEnd()}…`;
    let lo = 0;
    let hi = full.length - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      t.textContent = cut(mid);
      if (t.getComputedTextLength() <= room) lo = mid;
      else hi = mid - 1;
    }
    t.textContent = lo > 0 ? cut(lo) : '';
    const title = document.createElementNS(SVG_NS, 'title');
    title.textContent = full;
    t.append(title);
  }
  return true;
}

/** Runs [`fitSvgText`] once the svg is laid out (it is built detached). */
function fitTextWhenShown(svg) {
  if (typeof IntersectionObserver !== 'function' || !svg.querySelector('text')) return;
  const watch = new IntersectionObserver(() => {
    if (fitSvgText(svg)) watch.disconnect();
  });
  watch.observe(svg);
}

/**
 * An image-search grid the agent drew again with captions (same
 * `data.search`, later in the session) replaces the plain one: the plain
 * grid stays in the log but is not shown.
 */
function replacedByCaptioned(op, artifacts) {
  const search = op.data?.search;
  if (!search || op.data.captioned || !(artifacts instanceof Map)) return false;
  for (const other of artifacts.values()) {
    if (other !== op && other.data?.search === search && other.data.captioned) return true;
  }
  return false;
}

/**
 * Builds the figure for one artifact op and, when possible, upgrades it to
 * the plugin's interactive view. The fallback is visible immediately, and
 * comes back if the view fails to start (`ctx.onViewFail` is then called).
 */
export function artifactFigure(op, alt, ctx = {}) {
  if (!op) return textFigure(alt);
  if (replacedByCaptioned(op, ctx.artifacts)) {
    const gone = document.createElement('figure');
    gone.dataset.artifactId = op.artifactId;
    gone.hidden = true;
    gone.style.display = 'none';
    return gone;
  }
  const label = alt || op.data?.title || 'Figure';
  const figure = document.createElement('figure');
  figure.className = 'artifact-figure';
  figure.dataset.artifactId = op.artifactId;

  // The alt text names the image (fallback) or the frame (view, its title).
  const clean = cleanSvg(op.fallbackSvg);
  if (clean && /<svg[\s>]/i.test(clean)) {
    figure.innerHTML = clean;
    const svg = figure.querySelector('svg');
    if (svg) {
      svg.setAttribute('role', 'img');
      svg.setAttribute('aria-label', label);
      svg.removeAttribute('width');
      svg.removeAttribute('height');
      svg.style.maxWidth = '100%';
      svg.style.height = 'auto';
      if (op.data?.image) webImageCaption(figure, svg, op.data.image);
      fitTextWhenShown(svg);
    }
  } else {
    figure.textContent = alt ? `[${alt}]` : '[Figure]';
  }

  const plugin = getPlugin(op.pluginId);
  // A plugin that doesn't list this device's platform (a desktop-only one on
  // a phone) keeps the fallback, so its answer views stay unanswerable here.
  const canView = plugin && plugin.enabled !== false && plugin.hasView && plugin.onPlatform !== false;
  // One view serves all of a plugin's figures; a static figure (the core's
  // `artifacts::STATIC`, e.g. image-set's marked images) isn't one it draws.
  if (!canView || op.data?.static === true) return figure;

  const fallback = [...figure.childNodes];
  createViewHost({
    pluginId: op.pluginId,
    artifact: op,
    alt: label,
    answer: Boolean(ctx.answer),
    sessionId: ctx.sessionId ?? null,
    onSubmit: ctx.onSubmit ?? null,
    onFail: () => {
      figure.classList.remove('interactive');
      figure.replaceChildren(...fallback);
      ctx.onViewFail?.();
    },
  })
    .then((host) => {
      if (!figure.isConnected) {
        host.destroy();
        return;
      }
      figure.classList.add('interactive');
      figure.replaceChildren(host.el);
    })
    .catch(() => {
      // Missing plugin, older package or a platform without iframes: the
      // fallback already shown is the answer.
    });
  return figure;
}

function slotFigure(slot, ctx) {
  const id = slot.dataset.artifact;
  const alt = slot.dataset.alt ?? '';
  const op = ctx.artifacts?.get(id);
  return { id, figure: artifactFigure(op, alt, ctx) };
}

/**
 * Replaces every artifact slot under `root`; returns the ids that were
 * referenced (so the caller can append the rest after the message).
 */
export function resolveArtifacts(root, ctx = {}) {
  const referenced = new Set();
  if (!root?.querySelectorAll) return referenced;
  for (const slot of [...root.querySelectorAll('[data-artifact]')]) {
    const { id, figure } = slotFigure(slot, ctx);
    referenced.add(id);
    slot.replaceWith(figure);
  }
  return referenced;
}

/**
 * Appends artifacts created in a turn that the reply never referenced, in
 * creation order, after the message.
 */
export function appendUnreferenced(entry, ops, referenced, ctx = {}) {
  if (!Array.isArray(ops) || !ops.length) return;
  for (const op of ops) {
    if (!op || referenced.has(op.artifactId)) continue;
    entry.append(artifactFigure(op, op.data?.title || 'Figure', ctx));
  }
}
