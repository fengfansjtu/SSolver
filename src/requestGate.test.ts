// Run with `npm test` (Node's built-in test runner with TypeScript type stripping).
import assert from "node:assert/strict";
import { test } from "node:test";
import { RequestGate } from "./requestGate.ts";

/** Mirrors App.tsx's solve-status / solve-chunk handlers on top of RequestGate. */
function makeView() {
  const gate = new RequestGate();
  let answer = "";
  const reset = () => {
    gate.resetSeq();
    answer = "";
  };
  return {
    status(id: number, state: string) {
      if (gate.onStatus(id, state) === "reset") reset();
    },
    chunk(id: number, seq: number, delta: string) {
      const verdict = gate.chunk(id, seq);
      if (verdict === "stale" || verdict === "duplicate") return;
      if (verdict === "new") {
        reset();
        gate.chunk(id, seq);
      }
      answer += delta;
    },
    get answer() {
      return answer;
    },
  };
}

test("a late chunk of an older request is dropped", () => {
  const v = makeView();
  v.status(1, "streaming");
  v.chunk(1, 1, "Old-1 ");
  v.status(2, "capturing");
  v.status(2, "streaming");
  v.chunk(2, 1, "New");
  v.chunk(1, 2, "Old");
  v.chunk(2, 2, "Answer");
  assert.equal(v.answer, "NewAnswer");
});

test("a newer chunk arriving before its status starts a fresh answer", () => {
  const v = makeView();
  v.status(1, "streaming");
  v.chunk(1, 1, "old");
  v.chunk(2, 1, "fresh");
  v.status(2, "done");
  assert.equal(v.answer, "fresh");
});

test("the status of a request whose first chunk arrived early does not clear it", () => {
  const v = makeView();
  v.chunk(2, 1, "New");
  v.status(2, "streaming");
  v.chunk(2, 2, "Answer");
  v.status(2, "done");
  assert.equal(v.answer, "NewAnswer");
});

test("capturing then streaming of one request keeps chunks that follow", () => {
  const v = makeView();
  v.status(1, "streaming");
  v.chunk(1, 1, "previous");
  v.status(2, "capturing");
  assert.equal(v.answer, "previous");
  v.status(2, "streaming");
  assert.equal(v.answer, "");
  v.chunk(2, 1, "a");
  v.status(2, "streaming");
  v.chunk(2, 2, "b");
  assert.equal(v.answer, "ab");
});

test("a failed screenshot leaves the previous answer in place", () => {
  const v = makeView();
  v.status(1, "streaming");
  v.chunk(1, 1, "previous");
  v.status(1, "done");
  v.status(2, "capturing");
  v.status(2, "error");
  assert.equal(v.answer, "previous");
  v.status(3, "capturing");
  v.status(3, "streaming");
  v.chunk(3, 1, "next");
  assert.equal(v.answer, "next");
});

test("a chunk that overtakes the streaming status replaces the previous answer", () => {
  const v = makeView();
  v.status(1, "streaming");
  v.chunk(1, 1, "previous");
  v.status(2, "capturing");
  v.chunk(2, 1, "a");
  v.status(2, "streaming");
  v.chunk(2, 2, "b");
  assert.equal(v.answer, "ab");
});

test("late chunks after clear do not bring the answer back", () => {
  const v = makeView();
  v.status(3, "streaming");
  v.chunk(3, 1, "abc");
  v.status(4, "idle");
  v.chunk(3, 2, "late");
  assert.equal(v.answer, "");
});

test("stop keeps the partial answer and drops the stopped stream's late chunks", () => {
  const v = makeView();
  v.status(5, "streaming");
  v.chunk(5, 1, "partial");
  v.status(6, "done");
  v.chunk(5, 2, " more");
  assert.equal(v.answer, "partial");
});

test("duplicate deliveries of the same seq are ignored", () => {
  const v = makeView();
  v.status(7, "streaming");
  v.chunk(7, 1, "a");
  v.chunk(7, 1, "a");
  v.chunk(7, 2, "b");
  assert.equal(v.answer, "ab");
});

test("same request cannot regress from terminal done/error back to streaming or capturing", () => {
  const gate = new RequestGate();
  let state = "idle";
  const apply = (id: number, next: string) => {
    if (gate.onStatus(id, next) !== "stale") state = next;
  };

  apply(10, "capturing");
  apply(10, "streaming");
  apply(10, "done");
  apply(10, "streaming");
  apply(10, "capturing");
  assert.equal(state, "done");
  assert.equal(gate.chunk(10, 99), "stale");

  // Newer request ID cleanly resets terminal lock.
  apply(11, "capturing");
  assert.equal(state, "capturing");
  apply(11, "error");
  apply(11, "streaming");
  assert.equal(state, "error");
});
