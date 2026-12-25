// A session's own settings: the models, starting point and writing
// instructions it uses instead of the ones in Settings. Home's gear edits them
// for the session about to start; a session's head edits them while it runs.
// Everything left alone follows Settings.

import { call, message } from './api.js';
import { modelFields } from './modelfields.js';

const $ = (id) => document.getElementById(id);

const STARTING_POINTS = { measure: 'Measure me', quick: 'Quick check', new: "I'm new to this" };

let onSave = null; // what the open dialog does with its settings
let blocks = []; // one per role: { info, box, fields() }
let base = {}; // the settings the dialog opened with

/** Whether `own` (SessionSettings or null) changes anything. */
export const hasOwnSettings = (own) =>
  Boolean(own && (Object.keys(own.roles ?? {}).length || own.startingPoint != null || own.writingStyle != null));

export function initSessionSettings() {
  const dialog = $('session-settings');
  dialog.addEventListener('click', (e) => {
    if (e.target === dialog) dialog.close();
  });
  $('own-writing-on').addEventListener('change', (e) => {
    $('own-writing-field').hidden = !e.target.checked;
    if (e.target.checked) $('own-writing').focus({ preventScroll: true });
  });
  $('own-save').addEventListener('click', () => {
    const own = collect();
    if (own) save(own);
  });
  $('own-reset').addEventListener('click', () => save({ roles: {} }));
}

/**
 * Opens the dialog. `own` are the session's settings now (null: none),
 * `config` the app's `{ providers, settings }`. `isNew`: the session hasn't
 * started, so its starting point can still be chosen. `save(own)` stores the
 * result; a rejection stays in the dialog. Rejects when it can't open.
 */
export async function openSessionSettings({ own, config, isNew, save: store }) {
  const roles = await call('list_roles');
  const dialog = $('session-settings');
  if (dialog.open) return;
  const { settings } = config;
  onSave = store;
  base = own ?? {};
  say('');
  $('session-settings-heading').textContent = isNew ? 'Settings for the new session' : 'Settings for this session';
  renderRoles(roles, config);

  $('own-starting').hidden = !isNew;
  const point = $('own-starting-point');
  point.textContent = '';
  point.append(new Option(`Same as Settings (${STARTING_POINTS[settings.startingPoint ?? 'measure']})`, ''));
  for (const [value, label] of Object.entries(STARTING_POINTS)) point.append(new Option(label, value));
  point.value = base.startingPoint ?? '';

  const writes = base.writingStyle != null;
  $('own-writing-on').checked = writes;
  $('own-writing-field').hidden = !writes;
  $('own-writing').value = base.writingStyle ?? settings.writingStyle ?? '';

  $('own-reset').hidden = !hasOwnSettings(own);
  dialog.showModal();
  dialog.scrollTop = 0;
}

function say(text, error = false) {
  const el = $('own-status');
  el.textContent = text;
  el.classList.toggle('error', error);
}

function renderRoles(roles, { providers, settings }) {
  const host = $('own-models');
  host.textContent = '';
  blocks = [];
  if (!providers.some((p) => p.source && p.chat !== false)) {
    const help = document.createElement('p');
    help.className = 'help';
    help.textContent = 'Connect a provider in Settings first.';
    host.append(help);
    return;
  }
  const others = document.createElement('details');
  others.className = 'roles-optional';
  const summary = document.createElement('summary');
  summary.textContent = 'Other roles';
  others.append(summary);
  for (const info of roles) {
    const block = roleBlock(info, providers, settings);
    blocks.push(block);
    (info.role === 'tutor' ? host : others).append(block.el);
    if (info.role !== 'tutor' && block.box.checked) others.open = true;
  }
  host.append(others);
}

function roleBlock(info, providers, settings) {
  const own = base.roles?.[info.role] ?? null;
  const set = settings.roles?.[info.role] ?? null;
  const el = document.createElement('fieldset');
  el.className = 'role';
  el.dataset.role = info.role;
  const legend = document.createElement('legend');
  legend.textContent = info.label;
  const now = document.createElement('p');
  now.className = 'role-sub';
  now.textContent = set
    ? `In Settings: ${[providers.find((p) => p.id === set.provider)?.name ?? set.provider, set.model, set.effort].filter(Boolean).join(' · ')}`
    : info.role === 'tutor' ? 'In Settings: no model chosen' : 'In Settings: uses the Tutor model';
  const label = document.createElement('label');
  label.className = 'own-toggle';
  const box = document.createElement('input');
  box.type = 'checkbox';
  box.checked = Boolean(own);
  label.append(box, ' Use another model in this session');
  el.append(legend, now, label);

  let fields = null;
  const show = () => {
    if (box.checked && !fields) {
      const choice = own ?? set ?? settings.roles?.tutor ?? null;
      // Connected providers, and the chosen one even if it no longer is, so
      // the form never pairs its model with another provider.
      const options = providers
        .filter((p) => p.chat !== false && !p.video && !p.search && (p.source || p.id === choice?.provider))
        .map((p) => (p.source ? p : { ...p, name: `${p.name} (not connected)` }));
      fields = modelFields({ id: `own-${info.role}`, info, options, choice, say });
      el.append(fields.el);
    }
    if (fields) fields.el.hidden = !box.checked;
  };
  box.addEventListener('change', show);
  show();
  return { info, el, box, fields: () => fields };
}

/** What the form holds, or null after saying what is missing. */
function collect() {
  const own = { roles: {} };
  // Without a connected provider there are no blocks: keep what was chosen.
  if (!blocks.length) Object.assign(own.roles, base.roles);
  for (const { info, box, fields } of blocks) {
    if (!box.checked) continue;
    const choice = fields().value();
    if (!choice.model) {
      say(`Choose a model for ${info.label}.`, true);
      fields().focus();
      return null;
    }
    own.roles[info.role] = choice;
  }
  const point = $('own-starting-point').value;
  if (point) own.startingPoint = point;
  if ($('own-writing-on').checked) own.writingStyle = $('own-writing').value.trim();
  return own;
}

async function save(own) {
  say('Saving…');
  try {
    await onSave(own);
    $('session-settings').close();
  } catch (e) {
    say(message(e), true);
  }
}
