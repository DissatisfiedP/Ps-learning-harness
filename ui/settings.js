// Settings dialog: per-role model choices, provider connections, focus
// mode, and the theme override (the Sync section lives in sync.js). Statuses are inline
// (role="status") next to the control that caused them and persist until the next action in that group.

import { available, call, message } from './api.js';
import { escapeHtml } from './markdown.js';
import { initPluginSettings } from './pluginui.js';
import { dndSupport, focusPref, setFocusPref } from './focus.js';
import { modelSearch } from './modelsearch.js';
import { expandSection, initSections, restoreSections, setSectionSummary } from './disclosure.js';
import { syncSettingsOpened } from './sync.js';
import { initLibrarySettings, renderLibrarySettings } from './library.js';
import { initImageSetSettings, renderImageSetSettings } from './imagesets.js';
import { initPenSettings } from './pen.js';
import { initTabs, restoreTab, selectTab } from './tabs.js';

const dialog = document.getElementById('settings');
const modelForm = document.getElementById('model-form');
const providerList = document.getElementById('provider-list');
const themeChoice = document.getElementById('theme-choice');
const focusChoice = document.getElementById('focus-choice');
const startingPointChoice = document.getElementById('starting-point');
const startingPointStatus = document.getElementById('starting-point-status');
const writingStyleInput = document.getElementById('writing-style-input');
const writingStyleSave = document.getElementById('writing-style-save');
const writingStyleStatus = document.getElementById('writing-style-status');
const dictationEls = {
  provider: document.getElementById('dictation-provider'),
  hint: document.getElementById('dictation-hint'),
  modelField: document.getElementById('dictation-model-field'),
  model: document.getElementById('dictation-model'),
  languageField: document.getElementById('dictation-language-field'),
  language: document.getElementById('dictation-language'),
  save: document.getElementById('dictation-save'),
  status: document.getElementById('dictation-status'),
};
const videoEls = {
  section: document.getElementById('video-section'),
  key: document.getElementById('video-key'),
  keyStatus: document.getElementById('video-key-status'),
  off: document.getElementById('video-off'),
  maxMb: document.getElementById('video-max-mb'),
  maxMinutes: document.getElementById('video-max-minutes'),
  perDay: document.getElementById('video-per-day'),
  save: document.getElementById('video-save'),
  status: document.getElementById('video-status'),
};
const searchEls = {
  section: document.getElementById('search-section'),
  keys: document.getElementById('search-keys'),
};

const THEME_KEY = 'lh.theme';

let providers = [];
let settings = {};
let roles = []; // RoleInfo[]
let usage = []; // RoleUsageEntry[]
let models = new Map(); // provider id -> ModelInfo[]
const modelFetches = new Map(); // provider id -> Promise<ModelInfo[]> while a fetch runs
let login = null; // { state, authUrl } while WorkBuddy sign-in is pending
let claudeLogin = null; // { state, authUrl } while Claude sign-in awaits a pasted code
let codexLogin = null; // { state, authUrl } while ChatGPT sign-in awaits the browser redirect
let hooks = { changed: () => {}, pluginsChanged: () => {} };
let pluginSettings = null;

// Inline statuses that survive re-renders: key -> { text, error }.
const roleStatus = new Map();
const providerStatus = new Map();

export function initSettings(h) {
  hooks = h;
  pluginSettings = initPluginSettings({ onChanged: () => hooks.pluginsChanged?.() });
  dialog.addEventListener('close', () => {
    if (login) cancelLogin();
    if (claudeLogin) cancelClaudeLogin();
    if (codexLogin) cancelCodexLogin();
  });
  dialog.addEventListener('click', (e) => {
    if (e.target === dialog) dialog.close();
  });
  const saved = readTheme();
  for (const r of themeChoice.querySelectorAll('input')) {
    r.checked = r.value === saved;
    r.addEventListener('change', () => r.checked && setTheme(r.value));
  }
  for (const box of focusChoice.querySelectorAll('input[data-focus]')) {
    box.checked = focusPref(box.dataset.focus);
    box.addEventListener('change', () => setFocusPref(box.dataset.focus, box.checked));
  }
  startingPointChoice?.addEventListener('change', (e) => {
    if (e.target.name === 'starting-point' && e.target.checked) saveStartingPoint(e.target.value);
  });
  writingStyleInput?.addEventListener('input', () => {
    writingStyleSave.disabled = writingStyleInput.value.trim() === writingStyle();
    writingStyleStatus.textContent = '';
  });
  writingStyleSave?.addEventListener('click', saveWritingStyle);
  dictationEls.provider?.addEventListener('change', () => {
    // A model belongs to its service.
    dictationEls.model.value = '';
    showDictationFields();
  });
  for (const input of [dictationEls.model, dictationEls.language]) input?.addEventListener('input', showDictationFields);
  dictationEls.save?.addEventListener('click', saveDictation);
  for (const k of VIDEO_RULES) videoEls[k]?.addEventListener('input', videoRulesEdited);
  videoEls.save?.addEventListener('click', saveVideoRules);
  renderDndRow();
  initReminders();
  initSections('providers', 'sync');
  initLibrarySettings();
  initImageSetSettings();
  initTabs();
  initPenSettings();
}

// ---------- learning (ui-design §7.7.7) ----------

/** The stored default, or Measure me when the settings say nothing. */
const startingPoint = () => settings.startingPoint ?? 'measure';

function renderStartingPoint() {
  const value = startingPoint();
  for (const input of startingPointChoice?.querySelectorAll('input') ?? []) input.checked = input.value === value;
}

async function saveStartingPoint(value) {
  startingPointStatus.classList.remove('error');
  startingPointStatus.textContent = 'Saving…';
  try {
    await call('set_starting_point', { value });
    settings.startingPoint = value;
    startingPointStatus.textContent = 'Saved.';
  } catch (e) {
    startingPointStatus.textContent = message(e);
    startingPointStatus.classList.add('error');
    // Put the stored choice back: the radio must never claim a saved default.
    renderStartingPoint();
  }
}

/** The stored writing instructions; empty when the learner wrote none. */
const writingStyle = () => settings.writingStyle ?? '';

/** Shows the stored text, unless the learner is in the middle of editing it. */
function renderWritingStyle() {
  if (!writingStyleInput || !writingStyleSave.disabled) return;
  writingStyleInput.value = writingStyle();
}

async function saveWritingStyle() {
  const value = writingStyleInput.value.trim();
  writingStyleStatus.classList.remove('error');
  writingStyleStatus.textContent = 'Saving…';
  try {
    await call('set_writing_style', { value });
    settings.writingStyle = value;
    writingStyleInput.value = value;
    writingStyleSave.disabled = true;
    writingStyleStatus.textContent = value ? 'Saved. It applies from the next reply.' : 'Cleared.';
  } catch (e) {
    writingStyleStatus.textContent = message(e);
    writingStyleStatus.classList.add('error');
  }
}

// ---------- dictation (docs/dictation.md; ui-design §7.7.7) ----------

/** A choice with its empty fields as `null`, so two of them compare by value. */
const dictationShape = (c) => (c ? { provider: c.provider, model: c.model ?? null, language: c.language ?? null } : null);
const sameDictation = (a, b) => JSON.stringify(dictationShape(a)) === JSON.stringify(dictationShape(b));

/** What the form holds now, as the choice Save would store; `null` is Off. */
function dictationDraft() {
  const provider = dictationEls.provider.value;
  if (!provider) return null;
  return { provider, model: dictationEls.model.value.trim() || null, language: dictationEls.language.value.trim() || null };
}

/** Shows the stored choice, unless the learner is in the middle of changing it. */
function renderDictation() {
  if (!dictationEls.provider || !dictationEls.save.disabled) return;
  const choice = settings.dictation ?? null;
  // The services that can be chosen: connected ones, and the stored one even
  // if its key has since been removed, so the form says what is wrong.
  const offered = providers.filter((p) => p.speech && (p.source || p.id === choice?.provider));
  dictationEls.provider.textContent = '';
  dictationEls.provider.append(new Option('Off', ''));
  for (const p of offered) dictationEls.provider.append(new Option(p.source ? p.name : `${p.name} (not connected)`, p.id));
  dictationEls.provider.value = choice?.provider ?? '';
  dictationEls.model.value = choice?.model ?? '';
  dictationEls.language.value = choice?.language ?? '';
  showDictationFields();
}

/** The fields and the hint that go with the service selected in the form. */
function showDictationFields() {
  const p = providers.find((x) => x.id === dictationEls.provider.value);
  dictationEls.modelField.hidden = !p?.speech?.defaultModel;
  dictationEls.model.placeholder = p?.speech?.defaultModel ?? '';
  dictationEls.languageField.hidden = !p;
  let hint = '';
  if (!p) {
    const any = providers.some((x) => x.speech && x.source);
    const names = providers.filter((x) => x.speech).map((x) => x.name).join(', ');
    if (!any && names) hint = `Connect one of these under Models → Providers first: ${names}.`;
  } else if (!p.source) {
    hint = 'Not connected. Connect it under Models → Providers.';
  } else {
    hint = p.speech.live ? 'Your words appear while you speak.' : 'Your words appear when you stop.';
  }
  dictationEls.hint.textContent = hint;
  dictationEls.save.disabled = sameDictation(dictationDraft(), settings.dictation);
  dictationEls.status.textContent = '';
}

async function saveDictation() {
  const choice = dictationDraft();
  dictationEls.status.classList.remove('error');
  dictationEls.status.textContent = 'Saving…';
  try {
    await call('set_dictation', { choice });
    if (choice) settings.dictation = choice;
    else delete settings.dictation;
    dictationEls.save.disabled = true;
    dictationEls.status.textContent = choice ? 'Saved. Dictate is under the fields you write in.' : 'Dictation is off.';
    hooks.changed({ providers, settings });
  } catch (e) {
    dictationEls.status.textContent = message(e);
    dictationEls.status.classList.add('error');
  }
}

// ---------- video (ui-design §7.7.7) ----------

/** The rules' names in `get_settings().video`; each has a number field in `videoEls`. */
const VIDEO_RULES = ['maxMb', 'maxMinutes', 'perDay'];

/** The provider that watches videos (TwelveLabs). Its key is kept in this section only. */
const videoProvider = () => providers.find((p) => p.video);

/** Each group says its own status next to its controls: the key's under the key, the rules' under Save. */
const videoSay = (el) => (text, error = false) => {
  el.textContent = text;
  el.classList.toggle('error', error);
};
const sayVideoKey = videoSay(videoEls.keyStatus);
const sayVideoRules = videoSay(videoEls.status);

/** Shows the key's state and the stored rules, unless the learner is in the middle of changing the rules. */
function renderVideo() {
  if (!videoEls.section) return;
  const p = videoProvider();
  videoEls.section.hidden = !p || !settings.video;
  if (videoEls.section.hidden) return;
  renderVideoKey(p);
  if (videoEls.save.disabled) showVideoRules(settings.video);
  renderVideoDownloader();
}

/** yt-dlp's version is its release date (`2026.08.19`); its own warning starts at 90 days. */
const YTDLP_OLD_DAYS = 90;

/**
 * What `d` (`video_downloader`: yt-dlp's version or null, whether ffmpeg and
 * QuickJS-NG are installed, the sharpest picture) means for a YouTube video.
 */
export function downloaderLine(d, now = Date.now()) {
  const own = 'YouTube videos are downloaded by the app itself, at 360p.';
  if (!d.ytdlp) return `${own} With yt-dlp, ffmpeg and QuickJS-NG (qjs) installed they are downloaded at up to 720p.`;
  const released = Date.parse(d.ytdlp.split('.').slice(0, 3).join('-'));
  const old = (now - released) / 86_400_000 > YTDLP_OLD_DAYS
    ? ` This yt-dlp is more than ${YTDLP_OLD_DAYS} days old. YouTube changes often: update it when downloads start to fail.` : '';
  const fallback = `When yt-dlp fails, the app downloads the video itself at 360p.${old}`;
  if (!d.ffmpeg) return `YouTube videos are downloaded with yt-dlp ${d.ytdlp} at 360p: ffmpeg isn't installed, and a sharper picture has to be joined with its sound. ${fallback}`;
  const js = d.js ? '' : " QuickJS-NG (qjs) isn't installed: yt-dlp needs it, or Deno, to see every file YouTube offers.";
  return `YouTube videos are downloaded with yt-dlp ${d.ytdlp}, at up to ${d.maxHeight}p.${js} ${fallback}`;
}

/** The line saying what downloads YouTube videos here, asked for each time Settings opens. */
async function renderVideoDownloader() {
  const el = document.getElementById('video-downloader');
  if (!el) return;
  try {
    el.textContent = downloaderLine(await call('video_downloader'));
    el.hidden = false;
  } catch {
    // An older core has no such command; the line stays out.
    el.hidden = true;
  }
}

// ---------- search keys (Brave, Tavily, Serper) ----------

/** The providers that search the web or images. Their keys are kept in this section only. */
const searchProviders = () => providers.filter((p) => p.search);

const searchStatus = new Map(); // provider id -> { text, error }; survives the re-render a save causes

/** One block per search provider: the key field while there is no key; otherwise where the key comes from, with Remove for a saved one. */
function renderSearch() {
  const list = searchProviders();
  searchEls.section.hidden = !list.length;
  if (!list.length) return;
  const focused = searchEls.keys.contains(document.activeElement) ? document.activeElement.closest('[data-provider]')?.dataset.provider : null;
  searchEls.keys.textContent = '';
  for (const p of list) {
    const block = document.createElement('div');
    block.className = 'search-key';
    block.dataset.provider = p.id;
    const title = document.createElement('h3');
    title.textContent = p.name;
    const body = document.createElement('div');
    body.className = 'provider-body';
    const status = document.createElement('p');
    status.className = 'status';
    status.setAttribute('role', 'status');
    const shown = searchStatus.get(p.id);
    status.textContent = shown?.text ?? '';
    status.classList.toggle('error', Boolean(shown?.error));
    const say = (text, error = false) => {
      searchStatus.set(p.id, { text, error });
      status.textContent = text;
      status.classList.toggle('error', error);
    };
    const opts = { button: 'Save key', empty: 'Paste a key first.' };
    if (p.source) {
      const line = document.createElement('p');
      line.textContent = p.source === 'env' ? `Connected. The key comes from ${p.envVar}.` : 'Connected. The key is saved on this device.';
      body.append(line);
      if (p.source === 'saved') body.append(removeButton(p, 'Remove key', say));
      else body.append(keyRow(p, `${p.name} key (overrides ${p.envVar})`, say, opts));
    } else {
      body.append(keyRow(p, `${p.name} key`, say, opts));
    }
    const link = keyLink(p, say);
    if (link && p.source !== 'saved') body.append(link);
    block.append(title, body, status);
    searchEls.keys.append(block);
  }
  // Saving or removing a key replaced the control that had focus.
  if (focused) searchEls.keys.querySelector(`[data-provider="${focused}"] input, [data-provider="${focused}"] button`)?.focus({ preventScroll: true });
}

/** The key field while there is no key; otherwise where the key comes from, with Remove for a saved one. */
function renderVideoKey(p) {
  const hadFocus = videoEls.key.contains(document.activeElement);
  videoEls.key.textContent = '';
  if (p.source) {
    const line = document.createElement('p');
    line.id = 'video-key-state';
    line.textContent = p.source === 'env' ? `Connected. The key comes from ${p.envVar}.` : 'Connected. The key is saved on this device.';
    videoEls.key.append(line);
    if (p.source === 'saved') videoEls.key.append(removeButton(p, 'Remove key', sayVideoKey));
  } else {
    videoEls.key.append(keyRow(p, 'TwelveLabs API key', sayVideoKey, { button: 'Save key', empty: 'Paste a key first.' }));
    const link = keyLink(p, sayVideoKey);
    if (link) videoEls.key.append(link);
  }
  videoEls.off.hidden = Boolean(p.source);
  // Saving or removing the key replaced the control that had focus.
  if (hadFocus) videoEls.key.querySelector('input, button')?.focus({ preventScroll: true });
}

/** What the three fields hold, as numbers; `NaN` for one left empty. */
const videoDraft = () => Object.fromEntries(VIDEO_RULES.map((k) => [k, videoEls[k].valueAsNumber]));

function showVideoRules(rules) {
  for (const k of VIDEO_RULES) videoEls[k].value = rules[k];
  videoEls.save.disabled = true;
}

function videoRulesEdited() {
  const draft = videoDraft();
  videoEls.save.disabled = VIDEO_RULES.every((k) => draft[k] === settings.video[k]);
  sayVideoRules('');
}

async function saveVideoRules() {
  const rules = videoDraft();
  const bad = VIDEO_RULES.find((k) => !Number.isInteger(rules[k]) || rules[k] < 0);
  if (bad) {
    sayVideoRules('Enter a whole number in each field.', true);
    videoEls[bad].focus({ preventScroll: true });
    return;
  }
  sayVideoRules('Saving…');
  try {
    // The core keeps each rule inside its range and returns what it stored.
    const saved = await call('set_video_rules', { rules });
    settings.video = saved;
    showVideoRules(saved);
    sayVideoRules(`Saved: largest video ${saved.maxMb} MB, longest ${saved.maxMinutes} min, ${saved.perDay} new a day.`);
  } catch (e) {
    sayVideoRules(message(e), true);
  }
}

// ---------- focus (ui-design §7.8) ----------

/** The DND row shows only when a notification backend was detected; its label names it. */
async function renderDndRow() {
  const backend = await dndSupport();
  document.getElementById('focus-dnd-row').hidden = !backend;
  document.getElementById('focus-dnd-label').textContent = backend
    ? `Silence notifications in sessions (${backend})`
    : 'Silence notifications in sessions';
}

// ---------- practice reminders (phones only) ----------

const REMINDER_KEYS = { level: 'lh.reminders.level', time: 'lh.reminders.time' };
/** The slider's levels: how far apart reminders are (0 = none). */
const REMINDER_WORDS = ['Off', 'Weekly', 'Every few days', 'Daily'];
const REMINDER_TIME = '18:00';

const reminderEls = {
  section: document.getElementById('reminders-section'),
  level: document.getElementById('reminder-level'),
  word: document.getElementById('reminder-word'),
  timeRow: document.getElementById('reminder-time-row'),
  time: document.getElementById('reminder-time'),
  error: document.getElementById('reminder-error'),
};

/** UI-only preferences (localStorage, like the focus ones); default off, 18:00. */
function reminderPrefs() {
  let level = 0;
  let time = REMINDER_TIME;
  try {
    const n = Number.parseInt(localStorage.getItem(REMINDER_KEYS.level) ?? '', 10);
    if (n >= 0 && n < REMINDER_WORDS.length) level = n;
    const t = localStorage.getItem(REMINDER_KEYS.time) ?? '';
    if (/^([01]\d|2[0-3]):[0-5]\d$/.test(t)) time = t;
  } catch {
    // Storage unavailable: the defaults.
  }
  return { level, time };
}

function setReminderPref(name, value) {
  try {
    localStorage.setItem(REMINDER_KEYS[name], String(value));
  } catch {
    // Not persisted; the choice still applies until the app closes.
  }
}

let reminderSupport = null;

/** Whether this device can remind (phones only); asked once. */
function reminderSupported() {
  reminderSupport ??= available ? call('reminder_support').then(Boolean, () => false) : Promise.resolve(false);
  return reminderSupport;
}

/** Re-plans the device's reminders for the stored choice; rejects with what went wrong. */
function scheduleReminders() {
  const { level, time } = reminderPrefs();
  return call('reminders_sync', { level, time, utcOffsetMinutes: -new Date().getTimezoneOffset() });
}

/**
 * Home was shown or the app went to the background: what is due has moved on,
 * so plan again. Fire-and-forget; nothing happens with reminders off or on a
 * device that cannot remind.
 */
export async function refreshReminders() {
  if (!(await reminderSupported()) || reminderPrefs().level === 0) return;
  scheduleReminders().catch((e) => console.warn('reminders_sync:', message(e)));
}

function showReminderLevel(level) {
  reminderEls.word.textContent = REMINDER_WORDS[level];
  reminderEls.level.setAttribute('aria-valuetext', REMINDER_WORDS[level]);
  reminderEls.timeRow.hidden = level === 0;
}

/** After a change in the row: schedule for the stored choice and show a failure beside the control. */
async function applyReminders() {
  reminderEls.error.textContent = '';
  try {
    await scheduleReminders();
  } catch (e) {
    reminderEls.error.textContent = message(e);
  }
}

/** The row group stays hidden unless the device can remind. */
async function initReminders() {
  if (!(await reminderSupported())) return;
  const { level, time } = reminderPrefs();
  reminderEls.level.value = String(level);
  reminderEls.time.value = time;
  showReminderLevel(level);
  reminderEls.section.hidden = false;
  reminderEls.level.addEventListener('input', () => showReminderLevel(Number(reminderEls.level.value)));
  reminderEls.level.addEventListener('change', () => {
    const chosen = Number(reminderEls.level.value);
    showReminderLevel(chosen);
    setReminderPref('level', chosen);
    applyReminders();
  });
  reminderEls.time.addEventListener('change', () => {
    // A cleared field keeps the time already stored.
    if (!reminderEls.time.value) return;
    setReminderPref('time', reminderEls.time.value.slice(0, 5));
    applyReminders();
  });
}

// ---------- appearance ----------

function readTheme() {
  try {
    const v = localStorage.getItem(THEME_KEY);
    return v === 'light' || v === 'dark' ? v : 'system';
  } catch {
    return 'system';
  }
}

function setTheme(value) {
  const root = document.documentElement;
  if (value === 'light' || value === 'dark') root.dataset.theme = value;
  else delete root.dataset.theme;
  try {
    if (value === 'system') localStorage.removeItem(THEME_KEY);
    else localStorage.setItem(THEME_KEY, value);
  } catch {
    // Not persisted; the choice still applies to this window.
  }
}

// ---------- dialog ----------

/**
 * Opens Settings with Providers and Sync as this device left them. `to`:
 * "providers" opens Providers and focuses its heading; "model" does the same
 * only when no provider is connected (Model roles then points down to it).
 */
export async function openSettings({ to = null } = {}) {
  if (!dialog.open) {
    restoreSections();
    restoreTab();
  }
  if (to === 'providers' || to === 'model') selectTab('models', { remember: false });
  const sync = syncSettingsOpened();
  try {
    await reload();
  } catch (e) {
    modelForm.innerHTML = `<p class="status error" role="status">Couldn’t load settings: ${escapeHtml(message(e))}</p>`;
  }
  await sync;
  if (!dialog.open) dialog.showModal();
  renderDndRow();
  renderLibrarySettings();
  renderImageSetSettings();
  try {
    await pluginSettings?.render();
  } catch (e) {
    const el = document.getElementById('plugin-status');
    if (el) {
      el.textContent = `Couldn’t load plugins: ${message(e)}`;
      el.classList.add('error');
    }
  }
  if (to === 'providers' || (to === 'model' && !chatProviders().length)) {
    const heading = expandSection('providers');
    heading.scrollIntoView({ block: 'start' });
    heading.focus({ preventScroll: true });
  }
}

/** Current providers + settings, for callers outside the dialog. */
export async function loadConfig() {
  [providers, settings] = await Promise.all([call('list_providers'), call('get_settings')]);
  return { providers, settings };
}

async function reload() {
  await loadConfig();
  try {
    [roles, usage] = await Promise.all([call('list_roles'), call('role_usage')]);
  } catch {
    roles = [];
    usage = [];
  }
  renderProviders();
  renderSecretStorage();
  renderModelForm();
  renderStartingPoint();
  renderWritingStyle();
  renderDictation();
  renderVideo();
  renderSearch();
  hooks.changed({ providers, settings });
}

/** What Models → Providers lists; the video and image-search providers' keys are under Learning. */
const listedProviders = () => providers.filter((p) => !p.video && !p.search);
const connected = () => listedProviders().filter((p) => p.source);
/** The connected providers a role can use; one that only transcribes speech is not among them. */
const chatProviders = () => connected().filter((p) => p.chat !== false);

/** The Providers help line names where keys are kept; a fallback or an unreachable store adds a notice. */
async function renderSecretStorage() {
  const line = document.getElementById('secret-storage');
  const notice = document.getElementById('secret-storage-notice');
  let storage;
  try {
    storage = await call('secret_storage');
  } catch {
    return; // keep the static line
  }
  line.textContent =
    storage.backend === 'os'
      ? `Keys stay on this device, in ${storage.label}.`
      : storage.backend === 'file'
        ? 'Keys stay on this device, in a file only your account can read.'
        : 'Keys stay on this device.';
  notice.textContent = storage.notice ?? '';
  notice.hidden = !storage.notice;
}

function statusEl(map, key) {
  const p = document.createElement('p');
  p.className = 'status';
  p.setAttribute('role', 'status');
  const s = map.get(key);
  if (s) {
    p.textContent = s.text;
    p.classList.toggle('error', Boolean(s.error));
  }
  return p;
}

/** Sets a persisted status and mirrors it into the rendered element, if any. */
function setStatus(map, key, node, text, error = false) {
  if (text) map.set(key, { text, error });
  else map.delete(key);
  if (node?.isConnected) {
    node.textContent = text;
    node.classList.toggle('error', error);
  }
}

// ---------- model roles ----------

/** One fetch per provider at a time: every role picker opening at once shares it. */
function fetchModels(providerId, force = false) {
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

/** A provider's known models; `null` while the first fetch is still running. */
const knownModels = (providerId) => models.get(providerId) ?? (modelFetches.has(providerId) ? null : []);

const roleChoice = (role) => settings.roles?.[role] ?? null;
const usageFor = (role) => usage.find((u) => u.role === role)?.usage ?? { inputTokens: 0, outputTokens: 0 };

function renderModelForm() {
  if (!roles.length) {
    modelForm.innerHTML = '<p class="help">Connect a provider below, then pick its models here.</p>';
    return;
  }
  modelForm.textContent = '';
  const tutor = roles.find((r) => r.role === 'tutor');
  if (tutor) modelForm.append(roleFieldset(tutor, true));
  const others = roles.filter((r) => r.role !== 'tutor');
  if (others.length) {
    const group = document.createElement('details');
    group.className = 'roles-optional';
    const summary = document.createElement('summary');
    summary.textContent = 'Other roles (optional)';
    group.append(summary);
    for (const r of others) group.append(roleFieldset(r, false));
    modelForm.append(group);
  }
}

function roleFieldset(info, required) {
  const role = info.role;
  const choice = roleChoice(role);
  const unset = !choice;
  const options = chatProviders();
  const el = document.createElement('fieldset');
  el.className = 'role';
  el.dataset.role = role;
  const legendTail = required ? ' <span class="role-tag">required</span>' : '';
  const fallback = unset && !required ? ' <span class="role-tag">uses the Tutor model</span>' : '';
  el.innerHTML = `
    <legend>${escapeHtml(info.label)}${legendTail}${fallback}</legend>
    <p class="role-sub">${escapeHtml(info.weight)} · ${escapeHtml(info.phrase)}</p>
    <p class="role-help">${escapeHtml(info.guidance)}</p>
    <p class="meta" id="usage-${role}"></p>
    <div class="field">
      <label for="provider-${role}">Provider</label>
      <select class="input" id="provider-${role}">
        ${options.length
          ? options.map((p) => `<option value="${p.id}" ${p.id === choice?.provider ? 'selected' : ''}>${escapeHtml(p.name)}</option>`).join('')
          : '<option value="">No provider connected</option>'}
      </select>
    </div>
    <div class="field model-field">
      <label for="model-${role}">Model</label>
      <input class="input" id="model-${role}" autocomplete="off" spellcheck="false" placeholder="Search models or type an id" />
    </div>
    <div class="field" id="effort-field-${role}" hidden>
      <label for="effort-${role}">Reasoning effort</label>
      <select class="input" id="effort-${role}"></select>
    </div>
    <div class="warnings" id="warn-${role}"></div>
    <div class="actions">
      <button class="btn ${required ? 'primary' : 'secondary'}" type="button" data-act="save">Use this model</button>
      <button class="btn text" type="button" data-act="clear" ${unset ? 'disabled' : ''}>Clear</button>
      <button class="btn text" type="button" data-act="test">Test</button>
      <button class="btn text" type="button" data-act="reload">Reload models</button>
    </div>`;
  const status = statusEl(roleStatus, role);
  el.append(status);
  const say = (text, error = false) => setStatus(roleStatus, role, status, text, error);

  const providerSel = el.querySelector(`#provider-${role}`);
  const modelInput = el.querySelector(`#model-${role}`);
  const effortField = el.querySelector(`#effort-field-${role}`);
  const effortSel = el.querySelector(`#effort-${role}`);
  const warn = el.querySelector(`#warn-${role}`);
  modelInput.value = choice?.model ?? '';

  const describe = () => {
    const list = models.get(providerSel.value) ?? [];
    const modelInfo = list.find((m) => m.id === modelInput.value.trim());
    const efforts = modelInfo?.efforts ?? [];
    effortField.hidden = efforts.length === 0;
    const chosen = choice?.model === modelInfo?.id ? choice?.effort : null;
    effortSel.innerHTML = efforts
      .map((e) => `<option value="${e}" ${e === (chosen ?? modelInfo?.defaultEffort) ? 'selected' : ''}>${e}</option>`)
      .join('');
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

  el.querySelector('[data-act="save"]').addEventListener('click', async () => {
    if (!options.length) return say('Connect a provider first.', true);
    const c = {
      provider: providerSel.value,
      model: modelInput.value.trim(),
      effort: effortField.hidden ? null : effortSel.value,
    };
    say('Saving…');
    try {
      await call('set_role_model', { role, choice: c });
      say(`Saved — ${info.label} uses ${c.model}`);
      await reload();
    } catch (e) {
      say(message(e), true);
    }
  });

  el.querySelector('[data-act="clear"]').addEventListener('click', async () => {
    say('');
    try {
      await call('set_role_model', { role, choice: null });
      say(required ? 'Cleared.' : `Cleared — ${info.label} uses the Tutor model`);
      await reload();
    } catch (e) {
      say(message(e), true);
    }
  });

  el.querySelector('[data-act="test"]').addEventListener('click', async () => {
    say('Testing…');
    try {
      const r = await call('test_role', { role });
      say(r.called ? 'Tool call OK' : 'The model did not call the tool.', !r.called);
      await reload();
    } catch (e) {
      say(message(e), true);
    }
  });

  el.querySelector('[data-act="reload"]').addEventListener('click', async () => {
    say('Reloading models…');
    const list = await fill(providerSel.value, modelInput.value.trim() || null, true);
    if (list.length) say(`Model list refreshed (${list.length}).`);
  });

  renderUsage(el.querySelector(`#usage-${role}`), usageFor(role));
  if (options.length) fill(providerSel.value, choice?.model);
  return el;
}

function renderUsage(node, u) {
  const fmt = (n) => `${(n ?? 0).toLocaleString()} tok`;
  node.textContent = `Usage: in ${fmt(u.inputTokens)} · out ${fmt(u.outputTokens)}`;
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

/** After the first provider connects, choose its first model as the Tutor so
 * the app is usable at once. */
async function autoPick(providerId) {
  if (settings.roles?.tutor) return;
  const list = await fetchModels(providerId, true);
  if (!list.length) return;
  const m = list[0];
  await call('set_role_model', {
    role: 'tutor',
    choice: { provider: providerId, model: m.id, effort: m.defaultEffort ?? null },
  });
}

// ---------- providers ----------

function statusText(p) {
  if (!p.source) return 'Not connected';
  if (p.source === 'env') return `From ${p.envVar}`;
  if (p.account) return `Signed in as ${p.account}`;
  return p.credential === 'workbuddy-account' || p.credential === 'claude-subscription' || p.credential === 'chatgpt-subscription'
    ? 'Connected'
    : 'Key saved';
}

// Provider ids whose body is expanded. Subscription providers start open.
const expanded = new Set(['workbuddy', 'claude-code', 'openai-codex']);

function renderProviders() {
  const focusedId = document.activeElement?.closest?.('.provider')?.dataset.id;
  providerList.textContent = '';
  // Subscription providers first, then connected providers, then the rest.
  const rank = (p) => (p.id === 'workbuddy' || p.id === 'claude-code' || p.id === 'openai-codex' ? 0 : p.source ? 1 : 2);
  const ordered = listedProviders().sort((a, b) => rank(a) - rank(b));
  for (const p of ordered) providerList.append(providerRow(p));
  const n = connected().length;
  setSectionSummary('providers', n ? `${n} connected` : 'None connected');
  // Keep keyboard users on the row they were working in.
  if (focusedId) providerList.querySelector(`.provider[data-id="${CSS.escape(focusedId)}"] .provider-toggle`)?.focus({ preventScroll: true });
}

function providerRow(p) {
  const el = document.createElement('div');
  const open = expanded.has(p.id) || (login && p.id === 'workbuddy') || (claudeLogin && p.id === 'claude-code') || (codexLogin && p.id === 'openai-codex');
  el.className = 'provider';
  el.dataset.id = p.id;
  const bodyId = `provider-body-${p.id}`;
  el.innerHTML = `
    <div class="provider-head">
      <span class="provider-name">${escapeHtml(p.name)}</span>
      <span class="provider-state">${escapeHtml(statusText(p))}</span>
      <button class="btn secondary provider-toggle" type="button" aria-expanded="${open}" aria-controls="${bodyId}">${open ? 'Close' : p.source ? 'Manage' : 'Connect'}</button>
    </div>
    <div class="provider-body" id="${bodyId}" ${open ? '' : 'hidden'}></div>`;
  el.querySelector('.provider-toggle').addEventListener('click', () => {
    if (expanded.has(p.id)) expanded.delete(p.id);
    else expanded.add(p.id);
    renderProviders();
  });
  const status = statusEl(providerStatus, p.id);
  const say = (text, error = false) => setStatus(providerStatus, p.id, status, text, error);
  if (open) {
    const body = el.querySelector('.provider-body');
    if (p.id === 'workbuddy') workbuddyBody(p, body, say);
    else if (p.id === 'claude-code') claudeBody(p, body, say);
    else if (p.id === 'openai-codex') codexBody(p, body, say);
    else keyBody(p, body, say);
  }
  el.append(status);
  return el;
}

let keyFieldId = 0;

/** `button` names the save button; `empty` is what to say when it is pressed with nothing in the field. */
function keyRow(p, label, say, { button = 'Save', empty = '' } = {}) {
  const id = `key-${p.id}-${++keyFieldId}`;
  const row = document.createElement('div');
  row.className = 'field';
  row.innerHTML = `
    <label for="${id}">${escapeHtml(label)}</label>
    <div class="inline-field">
      <input class="input" id="${id}" type="password" autocomplete="off" spellcheck="false" />
      <button class="btn secondary" type="button">${escapeHtml(button)}</button>
    </div>`;
  const input = row.querySelector('input');
  const save = async () => {
    const key = input.value.trim();
    if (!key) {
      if (empty) say(empty, true);
      return input.focus({ preventScroll: true });
    }
    say('Saving…');
    try {
      await call('save_api_key', { provider: p.id, key });
      if (p.chat !== false) await autoPick(p.id);
      say(`${p.name} connected.`);
      models.delete(p.id);
      await reload();
    } catch (e) {
      say(message(e), true);
    }
  };
  row.querySelector('button').addEventListener('click', save);
  input.addEventListener('keydown', (e) => e.key === 'Enter' && save());
  return row;
}

function keyLink(p, say, text = 'Get a key') {
  if (!p.keyUrl) return null;
  const a = document.createElement('button');
  a.type = 'button';
  a.className = 'btn text';
  a.textContent = `${text} ↗`;
  a.addEventListener('click', () => call('open_external', { url: p.keyUrl }).catch((e) => say(message(e), true)));
  return a;
}

function removeButton(p, label, say) {
  const b = document.createElement('button');
  b.type = 'button';
  b.className = 'btn secondary';
  b.textContent = label;
  b.addEventListener('click', async () => {
    say('');
    try {
      await call('remove_credential', { provider: p.id });
      models.delete(p.id);
      await reload();
    } catch (e) {
      say(message(e), true);
    }
  });
  return b;
}

function keyBody(p, body, say) {
  if (p.chat === false) {
    const note = document.createElement('p');
    note.className = 'help';
    note.textContent = 'For dictation only: choose it under Learning → Dictation.';
    body.append(note);
  }
  if (p.source === 'saved') {
    body.append(removeButton(p, 'Remove key', say));
  } else {
    body.append(keyRow(p, p.source === 'env' ? `API key (overrides ${p.envVar})` : 'API key', say));
    const link = keyLink(p, say);
    if (link) body.append(link);
  }
  body.append(baseUrlDetails(p, say));
}

function baseUrlDetails(p, say) {
  const d = document.createElement('details');
  const id = `base-url-${p.id}`;
  d.innerHTML = `
    <summary>Advanced</summary>
    <div class="field">
      <label for="${id}">Base URL</label>
      <div class="inline-field">
        <input class="input" id="${id}" spellcheck="false" placeholder="${escapeHtml(p.defaultBaseUrl ?? '')}" value="${escapeHtml(p.baseUrl ?? '')}" />
        <button class="btn secondary" type="button">Save</button>
      </div>
      <p class="help">For proxies or a local OpenAI-compatible server. Leave empty for the default.</p>
    </div>`;
  if (p.baseUrl) d.open = true;
  const input = d.querySelector('input');
  d.querySelector('button').addEventListener('click', async () => {
    say('Saving…');
    try {
      await call('set_base_url', { provider: p.id, url: input.value.trim() || null });
      // A different server serves a different list.
      models.delete(p.id);
      say('Base URL saved.');
      await reload();
    } catch (e) {
      say(message(e), true);
    }
  });
  return d;
}

function workbuddyBody(p, body, say) {
  if (p.source === 'saved') {
    body.append(removeButton(p, p.account ? 'Sign out' : 'Disconnect', say));
    return;
  }
  if (login) {
    body.innerHTML = `
      <p>Waiting for browser sign-in…</p>
      <div class="actions">
        <button class="btn secondary" type="button" data-act="reopen">Reopen sign-in ↗</button>
        <button class="btn text" type="button" data-act="cancel">Cancel</button>
      </div>`;
    body.querySelector('[data-act="reopen"]').addEventListener('click', () => call('open_external', { url: login.authUrl }).catch((e) => say(message(e), true)));
    body.querySelector('[data-act="cancel"]').addEventListener('click', cancelLogin);
    return;
  }
  const signIn = document.createElement('button');
  signIn.type = 'button';
  signIn.className = 'btn secondary';
  signIn.textContent = 'Sign in with WorkBuddy';
  signIn.addEventListener('click', () => startLogin(signIn, say));
  const hint = document.createElement('p');
  hint.className = 'help';
  hint.textContent = 'Uses WorkBuddy credits.';
  const alt = document.createElement('details');
  alt.innerHTML = '<summary>Use an API key instead</summary>';
  alt.append(keyRow(p, 'WorkBuddy API key', say));
  const link = keyLink(p, say, 'Create a key on workbuddy.ai');
  if (link) alt.append(link);
  body.append(signIn, hint, alt);
}

async function startLogin(button, say) {
  button.disabled = true;
  say('');
  try {
    login = await call('workbuddy_login_start');
    renderProviders();
    const account = await call('workbuddy_login_wait', { state: login.state });
    login = null;
    await autoPick('workbuddy');
    say(account ? `Signed in as ${account}.` : 'Signed in to WorkBuddy.');
    models.delete('workbuddy');
    await reload();
  } catch (e) {
    const wasCancelled = !login;
    login = null;
    if (!wasCancelled) say(message(e), true);
    renderProviders();
  }
}

function cancelLogin() {
  login = null;
  call('workbuddy_login_cancel').catch(() => {});
  renderProviders();
}

// ---------- Claude subscription sign-in (Claude Code OAuth) ----------

function claudeBody(p, body, say) {
  if (p.source === 'saved') {
    body.append(removeButton(p, p.account ? 'Sign out' : 'Disconnect', say));
    return;
  }
  if (claudeLogin) {
    body.innerHTML = `
      <p class="help">Paste the code from the browser.</p>
      <div class="field">
        <label for="claude-code-input">Authorization code</label>
        <div class="inline-field">
          <input class="input" id="claude-code-input" type="text" autocomplete="off" spellcheck="false" placeholder="code#state" />
          <button class="btn secondary" type="button" data-act="submit">Submit</button>
        </div>
      </div>
      <div class="actions">
        <button class="btn text" type="button" data-act="reopen">Reopen sign-in ↗</button>
        <button class="btn text" type="button" data-act="cancel">Cancel</button>
      </div>`;
    const input = body.querySelector('#claude-code-input');
    const submit = () => submitClaudeCode(input.value, say);
    body.querySelector('[data-act="submit"]').addEventListener('click', submit);
    input.addEventListener('keydown', (e) => e.key === 'Enter' && submit());
    body.querySelector('[data-act="reopen"]').addEventListener('click', () =>
      call('open_external', { url: claudeLogin.authUrl }).catch((e) => say(message(e), true)));
    body.querySelector('[data-act="cancel"]').addEventListener('click', cancelClaudeLogin);
    input.focus({ preventScroll: true });
    return;
  }
  const signIn = document.createElement('button');
  signIn.type = 'button';
  signIn.className = 'btn secondary';
  signIn.textContent = 'Sign in with Claude';
  signIn.addEventListener('click', () => startClaudeLogin(signIn, say));
  const hint = document.createElement('p');
  hint.className = 'help';
  hint.textContent = 'Uses your Claude Pro/Max plan.';
  body.append(signIn, hint);
}

async function startClaudeLogin(button, say) {
  button.disabled = true;
  say('');
  try {
    claudeLogin = await call('claude_login_start');
    renderProviders();
  } catch (e) {
    button.disabled = false;
    say(message(e), true);
  }
}

async function submitClaudeCode(code, say) {
  if (!code.trim()) return;
  say('Signing in…');
  try {
    const account = await call('claude_login_submit', { code });
    claudeLogin = null;
    await autoPick('claude-code');
    say(account ? `Signed in as ${account}.` : 'Signed in to Claude.');
    models.delete('claude-code');
    await reload();
  } catch (e) {
    say(message(e), true);
  }
}

function cancelClaudeLogin() {
  claudeLogin = null;
  call('claude_login_cancel').catch(() => {});
  renderProviders();
}

// ---------- ChatGPT sign-in (Codex OAuth, loopback redirect) ----------

function codexBody(p, body, say) {
  if (p.source === 'saved') {
    body.append(removeButton(p, p.account ? 'Sign out' : 'Disconnect', say));
    return;
  }
  if (codexLogin) {
    body.innerHTML = `
      <p>Waiting for browser sign-in…</p>
      <div class="actions">
        <button class="btn secondary" type="button" data-act="reopen">Reopen sign-in ↗</button>
        <button class="btn text" type="button" data-act="cancel">Cancel</button>
      </div>`;
    body.querySelector('[data-act="reopen"]').addEventListener('click', () =>
      call('open_external', { url: codexLogin.authUrl }).catch((e) => say(message(e), true)));
    body.querySelector('[data-act="cancel"]').addEventListener('click', cancelCodexLogin);
    return;
  }
  const signIn = document.createElement('button');
  signIn.type = 'button';
  signIn.className = 'btn secondary';
  signIn.textContent = 'Sign in with ChatGPT';
  signIn.addEventListener('click', () => startCodexLogin(signIn, say));
  const hint = document.createElement('p');
  hint.className = 'help';
  hint.textContent = 'Uses your ChatGPT Plus/Pro plan.';
  body.append(signIn, hint);
}

async function startCodexLogin(button, say) {
  button.disabled = true;
  say('');
  try {
    codexLogin = await call('codex_login_start');
    renderProviders();
    const account = await call('codex_login_wait');
    codexLogin = null;
    await autoPick('openai-codex');
    say(account ? `Signed in as ${account}.` : 'Signed in to ChatGPT.');
    models.delete('openai-codex');
    await reload();
  } catch (e) {
    const wasCancelled = !codexLogin;
    codexLogin = null;
    if (!wasCancelled) say(message(e), true);
    renderProviders();
  }
}

function cancelCodexLogin() {
  codexLogin = null;
  call('codex_login_cancel').catch(() => {});
  renderProviders();
}
