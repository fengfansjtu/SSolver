/**
 * Decides which backend events belong to the answer currently on screen.
 *
 * Request ids only grow (every capture, regenerate, stop and clear starts a new one), so an event
 * older than the newest id seen is a late event from an aborted / stopped / cleared request and is
 * dropped. Within one request, chunks carry an increasing `seq`, so duplicates are dropped too.
 */
export class RequestGate {
  private current = 0;
  private lastSeq = 0;
  private terminal = false;
  /** The current request is still capturing, so the previous answer is still on screen. */
  private previousShown = false;

  /** "stale": drop it. "new": first event of a newer request. "same": the current request. */
  status(requestId: number): "stale" | "new" | "same" {
    if (requestId < this.current) return "stale";
    if (requestId > this.current) {
      this.current = requestId;
      this.lastSeq = 0;
      this.terminal = false;
      this.previousShown = false;
      return "new";
    }
    return "same";
  }

  /**
   * "stale" / "duplicate": drop it. "new": append it to a fresh answer (a newer request whose
   * status event has not arrived yet). "ok": append it to the current answer.
   */
  chunk(requestId: number, seq: number): "stale" | "duplicate" | "new" | "ok" {
    const kind = this.status(requestId);
    if (kind === "stale") return "stale";
    if (kind === "same" && this.terminal) return "stale";
    if (seq <= this.lastSeq) return "duplicate";
    this.lastSeq = seq;
    const startsFresh = kind === "new" || this.previousShown;
    this.previousShown = false;
    return startsFresh ? "new" : "ok";
  }

  /**
   * Handles a status event. "stale": drop it (including late non-terminal events after the same
   * request has already reached "done" or "error"). "reset": a newer request starts a fresh
   * answer (streaming / idle), so clear the old one. "keep": apply the state but keep the answer.
   * Capturing keeps it too: if the screenshot fails, the previous answer is all there is.
   */
  onStatus(requestId: number, state: string): "stale" | "reset" | "keep" {
    const verdict = this.status(requestId);
    if (verdict === "stale") return "stale";
    if (verdict === "same" && this.terminal) return "stale";
    if (state === "done" || state === "error") {
      this.terminal = true;
    }
    if (state === "capturing") {
      if (verdict === "new") this.previousShown = true;
      return "keep";
    }
    const startsFresh = state === "streaming" || state === "idle";
    if (!startsFresh || (verdict === "same" && !this.previousShown)) return "keep";
    this.previousShown = false;
    return "reset";
  }

  /** Forget chunk sequence numbers (the answer was reset for the current request). */
  resetSeq(): void {
    this.lastSeq = 0;
  }
}
