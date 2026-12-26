let serial = Date.now() * 1000;

/** A preview the backend draws while a control is held. One ordered IPC request
 * is in flight; intermediate frames are replaced. Heartbeats renew the backend's
 * lease while the control rests; ending (`null`) never writes configuration. */
export class HeldPreview<T> {
  private gesture = 0;
  private latest: { value: T } | null = null;
  private pending: { gesture: number; value: T | null } | null = null;
  private busy = false;
  private timer: ReturnType<typeof setInterval> | undefined;
  private releaseTimer: ReturnType<typeof setTimeout> | undefined;
  constructor(private send: (gesture: number, value: T | null) => Promise<unknown>) {}
  get lingering() { return this.releaseTimer !== undefined; }
  update(value: T) {
    clearTimeout(this.releaseTimer); this.releaseTimer = undefined;
    if (!this.gesture) {
      this.gesture = ++serial;
      this.timer = setInterval(() => {
        if (this.latest) this.enqueue(this.latest.value);
      }, 500);
    }
    this.latest = { value };
    this.enqueue(value);
  }
  /** Keep the last frame for a moment after release, then end. */
  linger() {
    clearTimeout(this.releaseTimer);
    this.releaseTimer = setTimeout(() => { this.releaseTimer = undefined; this.end(); }, 1200);
  }
  end() {
    if (this.lingering) return;
    if (!this.gesture) return;
    clearInterval(this.timer);
    this.enqueue(null);
    this.gesture = 0;
    this.latest = null;
  }
  close() { clearTimeout(this.releaseTimer); this.releaseTimer = undefined; this.end(); }
  private enqueue(value: T | null) {
    this.pending = { gesture: this.gesture, value };
    void this.flush();
  }
  private async flush() {
    if (this.busy) return;
    this.busy = true;
    try {
      while (this.pending) {
        const frame = this.pending;
        this.pending = null;
        await this.send(frame.gesture, frame.value).catch(() => {});
      }
    } finally { this.busy = false; }
  }
}
