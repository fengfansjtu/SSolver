import assert from "node:assert/strict";
import { test } from "node:test";
import { initialUiLanguage, MESSAGES, rememberUiLanguage } from "./i18n.ts";

/** Every text, with the functions called with recognisable arguments. */
function texts(messages: object, path = ""): [string, string][] {
  return Object.entries(messages).flatMap(([key, value]) => {
    const name = path + key;
    if (typeof value === "string") return [[name, value] as [string, string]];
    if (typeof value === "function") {
      const args = Array.from({ length: value.length }, (_, i) => `<arg${i}>`);
      return [[name, value(...args)] as [string, string]];
    }
    return texts(value, `${name}.`);
  });
}

test("English texts are complete and contain no Chinese", () => {
  for (const [name, text] of texts(MESSAGES.en)) {
    assert.ok(text.trim(), `${name} is empty`);
    // Whoever ended up in the wrong language has to find the setting.
    if (name === "uiLanguage") continue;
    assert.doesNotMatch(text, /[\u3000-\u9fff\uff00-\uffef]/, name);
  }
});

test("both languages mention the same arguments", () => {
  const mentioned = (text: string) => [...new Set(text.match(/<arg\d>/g))].sort();
  const en = new Map(texts(MESSAGES.en));
  for (const [name, text] of texts(MESSAGES.zh)) {
    assert.deepEqual(mentioned(en.get(name) ?? ""), mentioned(text), name);
  }
});

test("the first frame is in the language of the last run, if that can be read", (t) => {
  const setGlobal = (name: string, value: PropertyDescriptor) => {
    const before = Object.getOwnPropertyDescriptor(globalThis, name);
    Object.defineProperty(globalThis, name, { configurable: true, ...value });
    t.after(() =>
      before ? Object.defineProperty(globalThis, name, before) : Reflect.deleteProperty(globalThis, name),
    );
  };
  const stored = new Map<string, string>();
  const storage = {
    getItem: (key: string) => stored.get(key) ?? null,
    setItem: (key: string, value: string) => stored.set(key, value),
  };
  setGlobal("localStorage", { value: storage });
  setGlobal("navigator", { value: { language: "zh-TW" } });
  assert.equal(initialUiLanguage(), "zh");
  rememberUiLanguage("en");
  assert.equal(initialUiLanguage(), "en");

  setGlobal("localStorage", {
    get() {
      throw new Error("denied");
    },
  });
  rememberUiLanguage("en");
  assert.equal(initialUiLanguage(), "zh");
});
