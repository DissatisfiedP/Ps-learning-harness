// One role's provider, model and reasoning effort fields, with the model lists
// they show. Settings (settings.js) and a session's own settings
// (sessionsettings.js) both use them.

import { call, message } from './api.js';
import { escapeHtml } from './markdown.js';
import { modelSearch } from './modelsearch.js';

const models = new Map(); // provider id -> ModelInfo[]
const modelFetches = new Map(); // provider id -> Promise<ModelInfo[]> while a fetch runs

/** One fetch per provider at a time: every role picker opening at once shares it. */
export function fetchModels(providerId, force = false) {
  if (!force && models.has(providerId)) return Promise.resolve(models.get(providerId));
  const running = modelFetches.get(providerId);
  if (running && !force) return running;
  const fetch = call('list_models', { provider: providerId, refresh: force })
    .then((list) => {
      models.set(providerId, list);
      return list;
    })
    .finally(() => {
      if (modelFetches.get(providerId) === fetch) modelFetches.delete(providerId);
    });
  modelFetches.set(providerId, fetch);
  return fetch;
}

/** The provider's credential or server changed: its list is read again when next needed. */
export function forgetModels(providerId) {
  models.delete(providerId);
}

/** A provider's known models; `null` while the first fetch is still running. */
const knownModels = (providerId) => models.get(providerId) ?? (modelFetches.has(providerId) ? null : []);

const EFFORTS = ['none', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max'];

/**
 * The effort to show for a model that offers `efforts`: `wanted` when it is
 * among them, else the nearest one (the higher of two as near). With nothing
 * wanted, the one nearest medium: a catalog lists efforts lowest first, so
 * the first is no default.
 */
export function pickEffort(efforts, wanted) {
  if (efforts.includes(wanted)) return wanted;
  const known = efforts.filter((e) => EFFORTS.includes(e));
  if (!known.length) return efforts[0] ?? null;
  const target = EFFORTS.indexOf(EFFORTS.includes(wanted) ? wanted : 'medium');
  const distance = (e) => Math.abs(EFFORTS.indexOf(e) - target);
  return known.reduce((best, e) => {
    const d = distance(e) - distance(best);
    return d < 0 || (d === 0 && EFFORTS.indexOf(e) > EFFORTS.indexOf(best)) ? e : best;
  });
}

/**
 * The fields for the role `info`, starting at `choice`. `id` keeps the element
 * ids unique in the page, `options` are the providers to offer, `say(text,
 * error)` shows a status.
 */
export function modelFields({ id, info, options, choice, say }) {
  const el = document.createElement('div');
  el.className = 'model-fields';
  el.innerHTML = `
    <div class="field">
      <label for="provider-${id}">Provider</label>
      <select class="input" id="provider-${id}">
        ${options.length
          ? options.map((p) => `<option value="${p.id}" ${p.id === choice?.provider ? 'selected' : ''}>${escapeHtml(p.name)}</option>`).join('')
          : '<option value="">No provider connected</option>'}
      </select>
    </div>
    <div class="field model-field">
      <label for="model-${id}">Model</label>
      <input class="input" id="model-${id}" autocomplete="off" spellcheck="false" placeholder="Search models or type an id" />
    </div>
    <div class="field" id="effort-field-${id}" hidden>
      <label for="effort-${id}">Reasoning effort</label>
      <select class="input" id="effort-${id}"></select>
    </div>
    <div class="warnings" id="warn-${id}"></div>`;
  const providerSel = el.querySelector(`#provider-${id}`);
  const modelInput = el.querySelector(`#model-${id}`);
  const effortField = el.querySelector(`#effort-field-${id}`);
  const effortSel = el.querySelector(`#effort-${id}`);
  const warn = el.querySelector(`#warn-${id}`);
  modelInput.value = choice?.model ?? '';
  // The learner's effort: it stays when they change the model or provider.
  let effort = choice?.effort ?? null;

  const isChoice = () => providerSel.value === choice?.provider && modelInput.value.trim() === choice?.model;

  const describe = () => {
    const list = models.get(providerSel.value) ?? [];
    const modelInfo = list.find((m) => m.id === modelInput.value.trim());
    const efforts = modelInfo?.efforts ?? [];
    effortField.hidden = efforts.length === 0;
    const shown = pickEffort(efforts, effort ?? modelInfo?.defaultEffort);
    effortSel.innerHTML = efforts
      .map((e) => `<option value="${escapeHtml(e)}" ${e === shown ? 'selected' : ''}>${escapeHtml(e)}</option>`)
      .join('');
    // What the chosen model was shown with counts as the learner's effort too.
    if (isChoice()) effort ??= shown;
    warn.innerHTML = warningLines(info, modelInfo);
  };

  const picker = modelSearch(modelInput, { models: () => knownModels(providerSel.value), onPick: describe });

  const fill = async (pid, preferred, force = false) => {
    let list = [];
    let failed = false;
    const loading = fetchModels(pid, force);
    picker.refresh();
    try {
      list = await loading;
    } catch (e) {
      failed = true;
      say(`Couldn’t load models: ${message(e)}`, true);
    }
    // The learner switched provider while this list loaded.
    if (providerSel.value !== pid) return list;
    if (!failed && !list.length) say('This provider listed no models; type an id instead.');
    // Don't overwrite what the learner is typing while the list loaded.
    if (document.activeElement !== modelInput) modelInput.value = preferred ?? list[0]?.id ?? modelInput.value;
    describe();
    picker.refresh();
    return list;
  };

  providerSel.addEventListener('change', () => {
    say('');
    fill(providerSel.value);
  });
  modelInput.addEventListener('input', describe);
  effortSel.addEventListener('change', () => (effort = effortSel.value));
  if (options.length) fill(providerSel.value, choice?.model);

  return {
    el,
    /** What the fields hold, as a ModelChoice. */
    value() {
      // Without a list (still loading, offline) the chosen model keeps its effort.
      const unlisted = isChoice() ? choice.effort ?? null : null;
      return {
        provider: providerSel.value,
        model: modelInput.value.trim(),
        effort: effortField.hidden ? unlisted : effortSel.value,
      };
    },
    /** Reads the provider's model list again; resolves with it. */
    reload: () => fill(providerSel.value, modelInput.value.trim() || null, true),
    focus: () => modelInput.focus(),
  };
}

function warningLines(info, modelInfo) {
  const lines = [];
  const caps = modelInfo?.capabilities;
  const unverified = (v) => v === undefined || v === null;
  if (!modelInfo) {
    lines.push('Not in catalog; capabilities unverified.');
  } else {
    if (unverified(caps?.toolCalls)) lines.push('Tool calling unverified.');
    else if (caps.toolCalls === false) lines.push('This model can’t call tools.');
    if (info.visionRelevant) {
      if (unverified(caps?.vision)) lines.push('Vision unverified.');
      else if (caps.vision === false) lines.push('This model has no vision.');
    }
  }
  const ctx = modelInfo?.contextWindow;
  if (info.minContext) {
    if (ctx === undefined || ctx === null) {
      lines.push(`${Math.round(info.minContext / 1000)}K+ context advised; unverified.`);
    } else if (ctx < info.minContext) {
      lines.push(`Context ${Math.round(ctx / 1000)}K; ${Math.round(info.minContext / 1000)}K+ advised.`);
    }
  }
  return lines.map((l) => `<p class="meta">Note: ${escapeHtml(l)}</p>`).join('');
}
