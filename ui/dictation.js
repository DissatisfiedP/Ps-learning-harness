// Dictation (docs/dictation.md; ui-design §7.2.20): a "Dictate" button under
// the fields the learner writes in. The page records the microphone, sends
// the audio to the backend in pieces, and puts the words where the caret
// was: while the learner speaks when the chosen service is a live one, when
// they stop otherwise. The buttons exist only while a service is chosen in
// Settings and the webview has a microphone API.

import { call, message } from './api.js';

const MIC = '<svg aria-hidden="true" focusable="false" viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="2" width="6" height="12" rx="3" /><path d="M5 11a7 7 0 0 0 14 0" /><path d="M12 18v4" /></svg>';
const STOP = '<svg aria-hidden="true" focusable="false" viewBox="0 0 24 24" width="16" height="16" fill="currentColor"><rect x="6" y="6" width="12" height="12" rx="2" /></svg>';

/** The one dictation running, if any: there is one microphone. */
let active = null;

const supported = () => Boolean(navigator.mediaDevices?.getUserMedia && window.AudioContext && window.AudioWorkletNode);

/** Show or hide every Dictate button: on while Settings names a service. */
export function dictationConfigured(settings) {
  const on = Boolean(settings?.dictation) && supported();
  document.documentElement.toggleAttribute('data-dictation', on);
  if (!on) active?.cancel();
}

/** A live service's transcript so far (`dictation` runtime events). */
export function dictationEvent(ev) {
  if (active && active.id === ev.id) active.heard(ev.text);
}

/** Give `textarea` a Dictate button. Safe to call twice. */
export function dictate(textarea) {
  if (!textarea || textarea.dataset.dictate !== undefined) return;
  textarea.dataset.dictate = '';
  const bar = document.createElement('div');
  bar.className = 'dictate';
  const button = document.createElement('button');
  button.type = 'button';
  button.className = 'btn text dictate-button';
  const status = document.createElement('span');
  status.className = 'dictate-status';
  status.setAttribute('role', 'status');
  bar.append(button, status);
  const ui = {
    textarea,
    /** `idle`, `starting`, `listening` or `finishing`, with the line beside the button. */
    show(state, text = '', error = false) {
      const listening = state === 'listening';
      button.innerHTML = `${listening ? STOP : MIC}<span>${listening ? 'Stop' : 'Dictate'}</span>`;
      button.setAttribute('aria-label', listening ? 'Stop dictating' : 'Dictate');
      button.disabled = state === 'starting' || state === 'finishing';
      status.textContent = text;
      status.classList.toggle('error', error);
      textarea.classList.toggle('dictating', state !== 'idle');
    },
  };
  ui.show('idle');
  button.addEventListener('click', () => {
    if (active?.ui === ui) active.stop();
    else start(ui);
  });
  // Escape gives the recording up; the field goes back to what it held.
  textarea.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && active?.ui === ui) {
      e.preventDefault();
      e.stopPropagation();
      active.cancel();
    }
  });
  // In a row with a Send button the bar goes under the row, not into it.
  const anchor = textarea.parentElement?.classList.contains('composer-row') ? textarea.parentElement : textarea;
  anchor.insertAdjacentElement('afterend', bar);
}

async function start(ui) {
  // One microphone. A recording elsewhere ends here, keeping its words; one
  // that is still starting or being transcribed is left to finish first.
  if (active && active.state !== 'listening') return;
  if (active) await active.stop();
  if (active) return;
  const session = new Dictation(ui);
  active = session;
  await session.start();
}

function microphoneMessage(err) {
  if (err?.name === 'NotAllowedError' || err?.name === 'SecurityError') return 'The microphone is blocked for this app. Allow it in your system settings.';
  if (err?.name === 'NotFoundError' || err?.name === 'OverconstrainedError') return 'No microphone was found.';
  if (err?.name === 'NotReadableError') return 'The microphone is in use or could not be opened.';
  return `The microphone could not be opened: ${message(err)}`;
}

function base64(buffer) {
  const bytes = new Uint8Array(buffer);
  let text = '';
  for (let i = 0; i < bytes.length; i += 0x8000) text += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
  return btoa(text);
}

/** The microphone as 16 kHz PCM pieces (ui/dictation-worklet.js). */
async function capture(stream, onPiece) {
  const context = new AudioContext();
  await context.audioWorklet.addModule('./dictation-worklet.js');
  // A context made after the microphone prompt can start suspended. It is
  // not waited for: a recording that delivers nothing is reported as that.
  context.resume().catch(() => {});
  const source = context.createMediaStreamSource(stream);
  const node = new AudioWorkletNode(context, 'dictation-capture', { numberOfInputs: 1, numberOfOutputs: 1, outputChannelCount: [1] });
  // Some engines only run a node that leads to the output; this one leads
  // there through silence.
  const mute = context.createGain();
  mute.gain.value = 0;
  let flushed = null;
  node.port.onmessage = (event) => {
    if (event.data === null) flushed?.();
    else onPiece(event.data);
  };
  source.connect(node);
  node.connect(mute);
  mute.connect(context.destination);
  return {
    /** Stop recording; resolves once the last piece has been handed over. */
    async stop() {
      const last = new Promise((resolve) => { flushed = resolve; });
      node.port.postMessage('flush');
      await Promise.race([last, new Promise((resolve) => setTimeout(resolve, 400))]);
      source.disconnect();
      node.disconnect();
      for (const track of stream.getTracks()) track.stop();
      await context.close().catch(() => {});
    },
  };
}

class Dictation {
  constructor(ui) {
    this.ui = ui;
    this.id = null;
    this.state = 'starting';
    this.sending = Promise.resolve();
  }

  async start() {
    const { ui } = this;
    const ta = ui.textarea;
    ui.show('starting', 'Starting…');
    let stream;
    try {
      stream = await navigator.mediaDevices.getUserMedia({ audio: { channelCount: 1, echoCancellation: true, noiseSuppression: true, autoGainControl: true } });
    } catch (err) {
      return this.end('', microphoneMessage(err));
    }
    this.stream = stream;
    // Given up while the system asked about the microphone.
    if (this.state !== 'starting') return this.release();
    try {
      const started = await call('dictation_start');
      if (this.state !== 'starting') {
        // Cancelled while the service was being reached.
        call('dictation_cancel', { id: started.id }).catch(() => {});
        return this.release();
      }
      this.id = started.id;
      this.recorder = await capture(stream, (piece) => this.send(piece));
      if (this.state !== 'starting') {
        call('dictation_cancel', { id: started.id }).catch(() => {});
        return this.release();
      }
      // The words go where the caret is; the field is theirs until they are in.
      this.before = ta.value.slice(0, ta.selectionStart);
      this.after = ta.value.slice(ta.selectionEnd);
      this.shown = ta.value;
      ta.readOnly = true;
      this.state = 'listening';
      ui.show('listening', started.live ? 'Listening…' : 'Listening… Your words appear when you stop.');
      this.limit = setTimeout(() => this.stop(), Math.max(1, started.maxSeconds - 1) * 1000);
      this.quiet = setTimeout(() => {
        if (!this.recording) this.end(null, 'Nothing is coming from the microphone.');
      }, 3000);
      // A form sent mid-recording takes the field with it.
      this.onSubmit = () => this.cancel({ keep: true });
      ta.form?.addEventListener('submit', this.onSubmit);
    } catch (err) {
      if (this.id) call('dictation_cancel', { id: this.id }).catch(() => {});
      return this.end('', message(err));
    }
    return undefined;
  }

  send(piece) {
    if (this.state !== 'listening' && this.state !== 'finishing') return;
    this.recording = true;
    const audio = base64(piece);
    this.sending = this.sending
      .then(() => (this.failed ? undefined : call('dictation_audio', { id: this.id, audio })))
      .catch((err) => {
        if (this.failed) return;
        this.failed = true;
        this.end(null, message(err));
      });
  }

  /** The words, at the place the caret was when the recording started. */
  write(text) {
    const ta = this.ui.textarea;
    // Sent, cleared or removed meanwhile: the field is no longer ours.
    if (!ta.isConnected || ta.value !== this.shown) return false;
    const lead = text && this.before && !/\s$/.test(this.before) ? ' ' : '';
    const trail = text && this.after && !/^\s/.test(this.after) ? ' ' : '';
    ta.value = this.before + lead + text + trail + this.after;
    this.shown = ta.value;
    const caret = (this.before + lead + text).length;
    ta.setSelectionRange(caret, caret);
    ta.dispatchEvent(new Event('input', { bubbles: true }));
    return true;
  }

  heard(text) {
    if (this.state === 'listening' || this.state === 'finishing') this.write(text.trim());
  }

  /** The learner stopped: wait for the finished text and put it in. */
  async stop() {
    if (this.state !== 'listening') return;
    this.state = 'finishing';
    this.ui.show('finishing', 'Transcribing…');
    clearTimeout(this.limit);
    clearTimeout(this.quiet);
    await this.recorder.stop();
    await this.sending;
    if (this.failed) return;
    try {
      const text = (await call('dictation_finish', { id: this.id })).trim();
      if (text) this.write(text);
      this.end(text ? '' : 'No speech was heard.');
    } catch (err) {
      this.end(null, message(err));
    }
  }

  /** Give the recording up. `keep` leaves the field as it is. */
  cancel({ keep = false } = {}) {
    if (this.state === 'ended') return;
    const recording = this.state === 'listening' || this.state === 'finishing';
    if (this.id) call('dictation_cancel', { id: this.id }).catch(() => {});
    if (recording && !keep) this.write('');
    this.end('');
  }

  /** Stop the microphone and hand the field back. */
  release() {
    clearTimeout(this.limit);
    clearTimeout(this.quiet);
    this.recorder?.stop();
    if (!this.recorder) for (const track of this.stream?.getTracks() ?? []) track.stop();
    const ta = this.ui.textarea;
    ta.readOnly = false;
    if (this.onSubmit) ta.form?.removeEventListener('submit', this.onSubmit);
    if (active === this) active = null;
  }

  /** Over: `error` (when given) is why it failed; words already in stay in. */
  end(text, error = null) {
    if (this.state === 'ended') return;
    const wasRecording = this.state === 'listening' || this.state === 'finishing';
    this.state = 'ended';
    this.release();
    if (error && this.id && wasRecording) call('dictation_cancel', { id: this.id }).catch(() => {});
    this.ui.show('idle', error ?? text ?? '', Boolean(error));
    const ta = this.ui.textarea;
    if (wasRecording && ta.isConnected && !ta.disabled) ta.focus({ preventScroll: true });
  }
}
