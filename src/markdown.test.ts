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

test("inline and display LaTeX formulas render with KaTeX", () => {
  const sample = [
    "4. 此时 $[l, r]$ 是以 $r$ 结尾的最长合法区间，用 `r - l + 1` 更新答案 `best`。",
    "- **$k = 0$ 的情况**：使 $l = r + 1$，由于 $0 \\le a_i \\le 10^6$，空间 $O(\\min(n, k))$。",
    "- 多个下划线不被当成斜体：$a_i + b_j = c_k$，中文：$\\text{长度} = r - l + 1$。",
    "- 括号写法：\\(O(n \\log n)\\) 与行内块公式 $$x^2 + y^2$$。",
    "",
    "$$",
    "dp[i] = \\max(dp[i-1], dp[i-2] + a_i)",
    "$$",
    "",
    "\\[",
    "\\sum_{i=1}^{n} a_i",
    "\\]",
  ].join("\n");
  const html = renderMarkdown(sample);
  assert.ok(html.includes('class="katex"'), html);
  assert.ok(html.includes('class="katex-display"'), html);
  // None of the LaTeX delimiters or raw commands should leak outside <annotation>.
  const visible = html.replace(/<annotation[^>]*>[\s\S]*?<\/annotation>/g, "");
  assert.ok(!visible.includes("$[l, r]$"), visible);
  assert.ok(!visible.includes("\\le"), visible);
  assert.ok(!visible.includes("\\min"), visible);
  assert.ok(!visible.includes("\\log"), visible);
  assert.ok(!visible.includes("\\sum"), visible);
  assert.ok(!visible.includes("<em>"), visible);
  assert.match(html, /<strong><span class="katex">/);
});

test("code, currency and escaped dollars are not treated as math", () => {
  assert.ok(!renderMarkdown("It costs $10 and $20, or $10-$20.").includes("katex"));
  assert.ok(!renderMarkdown("Price: \\$5 and \\$10.").includes("katex"));
  assert.ok(!renderMarkdown("Inline code `$x + y$` and `$a_i$`.").includes("katex"));
  assert.ok(!renderMarkdown("```bash\necho $HOME $PATH\n```").includes("katex"));
  assert.ok(!renderMarkdown("The $HOME variable and `echo $PATH`").includes("katex"));
  assert.ok(!renderMarkdown("花费100$，另一个花费200$。").includes("katex"));
  assert.ok(!renderMarkdown("$HOME/bin:$PATH").includes("katex"));
  assert.ok(!renderMarkdown("$FOO,$BAR").includes("katex"));

  for (const [input, kept, expectedTex] of [
    ["Costs $10, and complexity is $O(n)$.", "$10", "O(n)"],
    ["花费$5，复杂度为$O(n)$", "$5", "O(n)"],
    ["共$100，其中$n$是数量", "$100", "n"],
  ]) {
    const html = renderMarkdown(input);
    assert.ok(html.includes(kept), `${input} => ${html}`);
    assert.ok(html.includes(`>${expectedTex}</annotation>`), `${input} => ${html}`);
  }

  for (const input of ["长度$n$个", "$O(1)$/$O(n)$", "the $k$th item"]) {
    const html = renderMarkdown(input);
    assert.ok(html.includes('class="katex"'), `${input} => ${html}`);
  }
});

test("asterisks outside math do not pair with asterisks inside math", () => {
  const matrix = renderMarkdown("n*m 的矩阵，复杂度 $O(n*m)$");
  assert.ok(!matrix.includes("<em>"), matrix);
  assert.ok(matrix.includes(">O(n*m)</annotation>"), matrix);

  const paren = renderMarkdown("n*m 的矩阵，复杂度 \\(O(n*m)\\)");
  assert.ok(!paren.includes("<em>"), paren);
  assert.ok(paren.includes(">O(n*m)</annotation>"), paren);

  const italicMath = renderMarkdown("*$a^*$*");
  assert.match(italicMath, /<em><span class="katex">/);
  assert.ok(italicMath.includes(">a^*</annotation>"), italicMath);

  // Long prefix & surrogate-pair emoji before `*` + math must align maskedSrc tail with src.
  for (const input of [
    "🚀 n*m 的矩阵 $O(n*m)$",
    "前面有很多很多中文说明，然后 n*m 的矩阵，复杂度 $O(n*m)$",
    "前面有很多很多中文说明，然后 n*m 的矩阵，复杂度 \\(O(n*m)\\)",
  ]) {
    const html = renderMarkdown(input);
    assert.ok(!html.includes("<em>"), `${input} => ${html}`);
    assert.ok(html.includes(">O(n*m)</annotation>"), `${input} => ${html}`);
  }
});

test("unclosed streaming math and adversarial LaTeX stay safe", () => {
  const partial = renderMarkdown("时间复杂度 $O(\\min(n, ", true);
  assert.ok(!partial.includes("katex"), partial);
  assert.ok(partial.includes("$O(\\min(n, "), partial);

  for (const fence of ["```", "~~~"]) {
    const unclosedBlock = renderMarkdown(`$$\nx = 1\n\n${fence}bash\necho $$\n${fence}`, true);
    assert.ok(!unclosedBlock.includes("katex"), unclosedBlock);
    assert.ok(unclosedBlock.includes("language-bash") && unclosedBlock.includes("$$</code>"), unclosedBlock);
  }

  const hostile = renderMarkdown(
    "$\\href{javascript:alert(1)}{click}$ $\\url{https://evil.test}$ $\\includegraphics{https://evil.test/x.png}$",
  );
  assert.ok(!/<a[\s>]/i.test(hostile), hostile);
  assert.ok(!/href=/i.test(hostile), hostile);
  assert.ok(!/<img/i.test(hostile), hostile);

  // Macro definitions and oversized formulas fall back to escaped raw text instead of stalling.
  const start = performance.now();
  const macroBomb = renderMarkdown(`$\\def\\a{${"x".repeat(500)}}${"\\a".repeat(300)}$`);
  assert.ok(performance.now() - start < 200, "macro bomb took too long");
  assert.ok(!macroBomb.includes("katex"), macroBomb);
  assert.ok(macroBomb.includes("\\def\\a"), macroBomb);

  const newCmd = renderMarkdown("$$\\newcommand{\\x}{1}\\x$$");
  assert.ok(!newCmd.includes("katex"), newCmd);

  // Inline display-math fallback inside a paragraph must not produce nested <p> tags.
  const inlineMacro = renderMarkdown("前文 $$\\def\\a{1}\\a$$ 后文");
  assert.ok(!inlineMacro.includes("katex"), inlineMacro);
  assert.equal(inlineMacro.match(/<p>/g)?.length, 1, inlineMacro);

  const tooLong = renderMarkdown(`$${"x+".repeat(1005)}1$$`);
  assert.ok(!tooLong.includes("katex"), tooLong);

  // Deeply nested math (including < 2000 chars that hits renderMath's own catch) or markdown must never throw.
  for (const deep of [
    `$${"{".repeat(1999)}$`,
    `$${"{".repeat(5000)}${"}".repeat(5000)}$`,
    `$${"\\sqrt{".repeat(1000)}x${"}".repeat(1000)}$`,
    `$${"\\frac{1}{".repeat(1000)}x${"}".repeat(1000)}$`,
    `${"> ".repeat(5000)}hello`,
  ]) {
    const out = renderMarkdown(deep);
    assert.ok(out.length > 0);
  }
});

test("loose lists and task lists render formatting and formulas without escaping HTML or opening XSS", () => {
  const spaced = renderMarkdown([
    "1. **a** 与 `c`，复杂度 $O(n)$",
    "",
    "2. 含代码块：",
    "",
    "   ```cpp",
    "   int x = 1;",
    "   ```",
    "",
    "3. 恶意内容 <img src=x onerror=alert(1)> <script>alert(1)</script>",
  ].join("\n"));
  assert.ok(spaced.includes("<strong>a</strong>"), spaced);
  assert.ok(spaced.includes("<code>c</code>"), spaced);
  assert.ok(spaced.includes('class="katex"'), spaced);
  assert.ok(spaced.includes('language-cpp'), spaced);
  assert.ok(!spaced.includes("&lt;strong&gt;"), spaced);
  assert.ok(!spaced.includes("&lt;span class=&quot;katex&quot;"), spaced);
  assert.ok(!spaced.includes("<img"), spaced);
  assert.ok(!spaced.includes("<script"), spaced);
  assert.ok(spaced.includes("&lt;img"), spaced);

  const tasks = renderMarkdown("- [x] 已完成 $O(1)$\n\n- [ ] 待处理 <img src=x onerror=alert(1)>");
  assert.ok(tasks.includes("☑"), tasks);
  assert.ok(tasks.includes("☐"), tasks);
  assert.ok(tasks.includes('class="katex"'), tasks);
  assert.ok(!tasks.includes("&lt;input"), tasks);
  assert.ok(!tasks.includes("<img"), tasks);
});

test("repeated emphasis markers with unclosed math stay fast", () => {
  const start = performance.now();
  const out1 = renderMarkdown("*a \\(b ".repeat(1000));
  const out2 = renderMarkdown("**foo *bar* $a$** ".repeat(1000));
  const elapsed = performance.now() - start;
  assert.ok(elapsed < 2000, `maskMath cache regression: ${elapsed.toFixed(1)}ms`);
  assert.ok(out1.length > 0);
  assert.ok(out2.includes('class="katex"'));
});
