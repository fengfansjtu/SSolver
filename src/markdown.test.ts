import assert from "node:assert/strict";
import { test } from "node:test";
import { renderMarkdown } from "./markdown.ts";

test("raw HTML after an inline code-like tag stays escaped", () => {
  for (const tag of ["code", "pre", "kbd", "script"]) {
    for (const streaming of [false, true]) {
      const html = renderMarkdown(`文字 <${tag}><img src=x onerror=alert(1)//`, streaming);
      assert.ok(!html.includes("<img"), html);
      assert.ok(!html.includes(`<${tag}>`), html);
      assert.ok(html.includes("&lt;img"), html);
    }
  }
});

test("comparison operators inside inline HTML tags are shown literally", () => {
  assert.match(renderMarkdown("请用 <code>a<b && c</code> 比较"), /a&lt;b &amp;&amp; c/);
});

test("ordinary markdown and existing entities render as before", () => {
  assert.equal(renderMarkdown("a < b &lt; c &#39; **粗**").trim(), "<p>a &lt; b &lt; c &#39; <strong>粗</strong></p>");
  assert.match(renderMarkdown("- 项 `x<y`"), /<li>项 <code>x&lt;y<\/code><\/li>/);
  assert.match(renderMarkdown("\\<b\\>"), /&lt;b&gt;/);
});
