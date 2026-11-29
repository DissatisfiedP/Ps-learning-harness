// The microphone as the speech services want it (ui/dictation.js loads this
// as an AudioWorklet module): mono 16-bit PCM at 16 kHz, posted in pieces of
// a fifth of a second. The context runs at whatever rate the device does
// (44.1 or 48 kHz as a rule), so the samples are brought to 16 kHz here: each
// output sample is the mean of the input samples it spans, which is filter
// enough for speech. A device slower than 16 kHz has its samples repeated.

const RATE = 16000;
const PIECE = RATE / 5;

class DictationCapture extends AudioWorkletProcessor {
  constructor() {
    super();
    // Output samples owed per input sample, and how much of one is owed now.
    this.step = RATE / sampleRate;
    this.owed = 0;
    this.sum = 0;
    this.count = 0;
    this.last = 0;
    this.piece = new Int16Array(PIECE);
    this.filled = 0;
    this.port.onmessage = (event) => {
      if (event.data === 'flush') {
        this.post();
        // Nothing follows: the recording is whole.
        this.port.postMessage(null);
      }
    };
  }

  post() {
    if (!this.filled) return;
    const out = this.piece.slice(0, this.filled);
    this.filled = 0;
    this.port.postMessage(out.buffer, [out.buffer]);
  }

  push(value) {
    const clipped = Math.max(-1, Math.min(1, value));
    this.piece[this.filled++] = Math.round(clipped * 32767);
    if (this.filled === PIECE) this.post();
  }

  process(inputs) {
    const input = inputs[0]?.[0];
    if (!input) return true;
    for (let i = 0; i < input.length; i += 1) {
      this.sum += input[i];
      this.count += 1;
      this.owed += this.step;
      while (this.owed >= 1) {
        if (this.count) {
          this.last = this.sum / this.count;
          this.sum = 0;
          this.count = 0;
        }
        this.push(this.last);
        this.owed -= 1;
      }
    }
    return true;
  }
}

registerProcessor('dictation-capture', DictationCapture);
