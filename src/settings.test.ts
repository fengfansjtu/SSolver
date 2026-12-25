import assert from "node:assert/strict";
import { test } from "node:test";
import { normalizeSettings } from "./settings.ts";
import type { AppConfig } from "./types.ts";

test("numbers are corrected before the settings are sent", () => {
  const saved = { model: "old", http_port: 18765, cli_timeout_secs: 900 } as AppConfig;
  const send = (http_port: number, cli_timeout_secs: number) => {
    const sent = normalizeSettings({ ...saved, model: "new", http_port, cli_timeout_secs }, saved);
    assert.equal(sent.model, "new");
    return [sent.http_port, sent.cli_timeout_secs];
  };
  assert.deepEqual(send(20000, 1200), [20000, 1200]);
  assert.deepEqual(send(70000, 99999), [65535, 3600]);
  assert.deepEqual(send(1, 5), [1, 60]);
  // Left empty: as saved before.
  assert.deepEqual(send(0, 0), [18765, 900]);
});
