// What the demo "model" answers. Nothing on the website calls a real model.

export type Locale = "zh" | "en";

const CODE: Record<string, { fence: string; source: string }> = {
  "C++": {
    fence: "cpp",
    source: `#include <bits/stdc++.h>
using namespace std;

int main() {
    int n, k;
    cin >> n >> k;
    vector<int> a(n);
    for (int &x : a) cin >> x;

    unordered_map<int, int> cnt;
    int best = 0;
    for (int l = 0, r = 0; r < n; ++r) {
        ++cnt[a[r]];
        // @shrink
        while ((int)cnt.size() > k) {
            if (--cnt[a[l]] == 0) cnt.erase(a[l]);
            ++l;
        }
        // @valid
        best = max(best, r - l + 1);
    }
    cout << best << '\\n';
}`,
  },
  Python: {
    fence: "python",
    source: `from collections import defaultdict

n, k = map(int, input().split())
a = list(map(int, input().split()))

cnt = defaultdict(int)
best = l = 0
for r, x in enumerate(a):
    cnt[x] += 1
    # @shrink
    while len(cnt) > k:
        cnt[a[l]] -= 1
        if cnt[a[l]] == 0:
            del cnt[a[l]]
        l += 1
    # @valid
    best = max(best, r - l + 1)
print(best)`,
  },
  Java: {
    fence: "java",
    source: `import java.util.*;

public class Main {
    public static void main(String[] args) {
        Scanner in = new Scanner(System.in);
        int n = in.nextInt(), k = in.nextInt();
        int[] a = new int[n];
        for (int i = 0; i < n; i++) a[i] = in.nextInt();

        Map<Integer, Integer> cnt = new HashMap<>();
        int best = 0;
        for (int l = 0, r = 0; r < n; r++) {
            cnt.merge(a[r], 1, Integer::sum);
            // @shrink
            while (cnt.size() > k) {
                cnt.computeIfPresent(a[l++], (x, c) -> c == 1 ? null : c - 1);
            }
            // @valid
            best = Math.max(best, r - l + 1);
        }
        System.out.println(best);
    }
}`,
  },
  Go: {
    fence: "go",
    source: `package main

import (
	"bufio"
	"fmt"
	"os"
)

func main() {
	in := bufio.NewReader(os.Stdin)
	var n, k int
	fmt.Fscan(in, &n, &k)
	a := make([]int, n)
	for i := range a {
		fmt.Fscan(in, &a[i])
	}

	cnt := map[int]int{}
	best, l := 0, 0
	for r, x := range a {
		cnt[x]++
		// @shrink
		for len(cnt) > k {
			cnt[a[l]]--
			if cnt[a[l]] == 0 {
				delete(cnt, a[l])
			}
			l++
		}
		// @valid
		best = max(best, r-l+1)
	}
	fmt.Println(best)
}`,
  },
  Rust: {
    fence: "rust",
    source: `use std::{collections::HashMap, io::*};

fn main() {
    let mut s = String::new();
    stdin().read_to_string(&mut s).unwrap();
    let v: Vec<usize> = s.split_whitespace()
        .map(|x| x.parse().unwrap()).collect();
    let (k, a) = (v[1], &v[2..]);

    let mut cnt = HashMap::new();
    let (mut l, mut best) = (0, 0);
    for r in 0..a.len() {
        *cnt.entry(a[r]).or_insert(0) += 1;
        // @shrink
        while cnt.len() > k {
            let c = cnt.get_mut(&a[l]).unwrap();
            *c -= 1;
            if *c == 0 { cnt.remove(&a[l]); }
            l += 1;
        }
        // @valid
        best = best.max(r - l + 1);
    }
    println!("{best}");
}`,
  },
  TypeScript: {
    fence: "typescript",
    source: `import { readFileSync } from "node:fs";

const [, k, ...a] = readFileSync(0, "utf8").trim().split(/\\s+/).map(Number);

const cnt = new Map<number, number>();
let best = 0;
for (let l = 0, r = 0; r < a.length; r++) {
  cnt.set(a[r], (cnt.get(a[r]) ?? 0) + 1);
  // @shrink
  while (cnt.size > k) {
    const left = cnt.get(a[l])! - 1;
    if (left === 0) cnt.delete(a[l]);
    else cnt.set(a[l], left);
    l++;
  }
  // @valid
  best = Math.max(best, r - l + 1);
}
console.log(best);`,
  },
};

/** What the comments in the code above stand for. */
const COMMENTS: Record<Locale, Record<string, string>> = {
  zh: { "@shrink": "超过 k 种编号，左边界右移", "@valid": "此时 [l, r] 合法，更新答案" },
  en: { "@shrink": "More than k IDs: move the left end", "@valid": "[l, r] is valid now" },
};

const FIRST_SCREEN_ZH = `- 给定 \`n\` 个读数，求**最长的连续区段**
- 区段内不同的编号不能超过 \`k\` 种
- 截图里还没有出现**数据范围**，先按线性解法设计`;

const BOTH_SCREENS_ZH = `- 求最长的连续区段，不同编号不超过 \`k\` 种
- \`n ≤ 2×10⁵\`：需要接近线性的解法
- \`a[i] ≤ 10⁹\`：不能开数组计数，改用**哈希表**
- 样例核对：\`1 3 3 1\` 长度为 4 ✓`;

const FIRST_SCREEN_EN = `- Given \`n\` readings, find the **longest contiguous stretch**
- It may contain at most \`k\` different IDs
- The **limits** are not in the screenshot yet, so aim for a linear solution`;

const BOTH_SCREENS_EN = `- Find the longest contiguous stretch with at most \`k\` different IDs
- \`n ≤ 2×10⁵\`: the solution has to be close to linear
- \`a[i] ≤ 10⁹\`: too large for a counting array, so use a **hash map**
- Sample check: \`1 3 3 1\` has length 4 ✓`;

const EXPLANATION: Record<Locale, (shots: number, language: string) => string> = {
  zh: (shots, language) => `## 1. 题目理解与关键约束
${shots > 1 ? BOTH_SCREENS_ZH : FIRST_SCREEN_ZH}

## 2. 解题思路
1. 用**滑动窗口**维护区段 \`[l, r]\`
2. \`r\` 右移一格，用哈希表给新编号计数
3. 种类数超过 \`k\` 时右移 \`l\`，直到重新合法
4. 每一步都用 \`r - l + 1\` 更新答案

## 3. 复杂度分析
- 时间 \`O(n)\`：每个读数最多进、出窗口各一次
- 空间 \`O(k)\`：表里最多 \`k + 1\` 种编号

## 4. 参考代码 (${language})`,
  en: (shots, language) => `## 1. The problem and its key constraints
${shots > 1 ? BOTH_SCREENS_EN : FIRST_SCREEN_EN}

## 2. Approach
1. Keep the stretch \`[l, r]\` as a **sliding window**
2. Move \`r\` one step and count the new ID in a hash map
3. While there are more than \`k\` IDs, move \`l\` forward
4. After each step, update the answer with \`r - l + 1\`

## 3. Complexity
- Time \`O(n)\`: each reading enters and leaves the window at most once
- Space \`O(k)\`: the map holds at most \`k + 1\` IDs

## 4. Reference code (${language})`,
};

/** The answer to the problem on the page, of which `shots` screens have been captured. */
export function solution(shots: number, language: string, locale: Locale): string {
  const { fence, source } = CODE[language] ?? CODE["C++"];
  const code = source.replace(/@\w+/g, (name) => COMMENTS[locale][name]);
  return `${EXPLANATION[locale](shots, language)}
\`\`\`${fence}
${code}
\`\`\`
`;
}

export const FOLLOW_UP: Record<Locale, string> = {
  zh: "为什么左指针不用往回走？",
  en: "Why does the left pointer never move back?",
};

const FOLLOW_UP_ANSWER: Record<Locale, string> = {
  zh: `因为**合法性是单调的**：

- \`r\` 右移，窗口里的编号种类只会变多或不变
- 所以之前不合法的 \`l\`，之后依然不合法

两个指针都只向前走，总移动次数不超过 \`2n\`。
`,
  en: `Because **validity is monotonic**:

- Moving \`r\` forward never lowers the number of different IDs
- So an \`l\` that was invalid before stays invalid

Both pointers only move forward, at most \`2n\` steps in total.
`,
};

const NO_MODEL: Record<Locale, string> = {
  zh: `这里是网页演示，没有接入模型，所以答不了这个问题。

安装 SSolver 并在「设置」里选好模型后端，就可以在这里直接提问。
`,
  en: `This is a demo on a web page with no model behind it, so it cannot answer that.

Install SSolver and choose a model backend in the settings (设置) to ask your own questions here.
`,
};

export function reply(question: string, locale: Locale): string {
  return (question.trim() === FOLLOW_UP[locale] ? FOLLOW_UP_ANSWER : NO_MODEL)[locale];
}
