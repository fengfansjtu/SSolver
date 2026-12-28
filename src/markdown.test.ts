import assert from "node:assert/strict";
import { test } from "node:test";
import { renderMarkdown as render } from "./markdown.ts";

const renderMarkdown = (text: string, streaming = false) => render(text, "zh", streaming);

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

test("code is highlighted whatever way the language is written", () => {
  const highlighted = (info: string, code: string) =>
    renderMarkdown(`\`\`\`${info}\n${code}\n\`\`\``).includes('<span class="hljs-');
  for (const info of ["cpp", "C++", "c++17", "C++20", "cpp20", "c++2a", 'cpp title="main.cpp"', "cc", "c11"]) {
    assert.ok(highlighted(info, "int main() { return 0; }"), info);
  }
  for (const info of ["python", "py", "Python3", "python3.12", "py3", "python {.line-numbers}"]) {
    assert.ok(highlighted(info, "def f(): return 1"), info);
  }
  for (const [info, code] of [
    ["golang", "func main() {}"],
    ["rs", "fn main() {}"],
    ["ts", "const a: number = 1"],
    ["js", "const a = 1"],
    ["java17", "class A {}"],
    ["sh", 'echo "a"'],
  ]) {
    assert.ok(highlighted(info, code), info);
  }
  for (const info of ["", "text", "123", "unknown"]) {
    assert.ok(!highlighted(info, "int main() { return 0; }"), info);
  }
});

test("ordinary markdown and existing entities render as before", () => {
  assert.equal(renderMarkdown("a < b &lt; c &#39; **粗**").trim(), "<p>a &lt; b &lt; c &#39; <strong>粗</strong></p>");
  assert.match(renderMarkdown("- 项 `x<y`"), /<li>项 <code>x&lt;y<\/code><\/li>/);
  assert.match(renderMarkdown("\\<b\\>"), /&lt;b&gt;/);
});

test("labels are in the language of the interface", () => {
  const text = "```cpp\nint x;\n```\n\n![a<b](http://x/y.png)";
  assert.match(render(text, "zh"), />复制代码<[^]*\[图片: a&lt;b\]/);
  assert.match(render(text, "en"), />Copy code<[^]*\[Image: a&lt;b\]/);
});
