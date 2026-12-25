import assert from "node:assert/strict";
import { test } from "node:test";
import { isLocalEndpoint } from "./endpoint.ts";

test("local endpoints are recognized by host", () => {
  for (const url of [
    "http://localhost:11434/v1",
    "http://LocalHost/v1",
    "http://api.localhost:3000/v1",
    "http://127.0.0.1:8080/v1",
    "http://127.1.2.3/v1",
    "http://0.0.0.0:8000/v1",
    "http://[::1]:11434/v1",
    " localhost:11434/v1 ",
  ]) {
    assert.ok(isLocalEndpoint(url), url);
  }
  for (const url of [
    "https://localhost.example.com/v1",
    "https://127.0.0.1.example.com/v1",
    "https://notlocalhost/v1",
    "https://api.example.com/localhost/v1",
    "https://api.example.com/v1?via=127.0.0.1",
    "http://192.168.1.10:8000/v1",
    "",
  ]) {
    assert.ok(!isLocalEndpoint(url), url);
  }
});
