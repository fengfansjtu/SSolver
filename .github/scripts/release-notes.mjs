import { execFileSync } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";

const REPO = process.env.GITHUB_REPOSITORY || "fengfansjtu/SSolver";
const tauriConf = JSON.parse(fs.readFileSync("src-tauri/tauri.conf.json", "utf8"));
const version = process.env.RELEASE_VERSION || tauriConf.version;
const tag = `v${version}`;

function git(...args) {
  try {
    return execFileSync("git", args, { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }).trim();
  } catch {
    return "";
  }
}

/** Extracts the `## v<version>` (or `## <version>`) section from CHANGELOG.md, if present. */
function readChangelogSection(ver) {
  if (!fs.existsSync("CHANGELOG.md")) return "";
  const lines = fs.readFileSync("CHANGELOG.md", "utf8").replace(/\r\n/g, "\n").split("\n");
  const headerRe = new RegExp(`^##\\s+v?${ver.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}(?:\\s|$)`);
  const start = lines.findIndex((line) => headerRe.test(line.trim()));
  if (start === -1) return "";
  let end = lines.length;
  for (let i = start + 1; i < lines.length; i++) {
    if (/^##\s+/.test(lines[i])) {
      end = i;
      break;
    }
  }
  return lines.slice(start + 1, end).join("\n").trim();
}

/** Reads the body (lines after the first subject line) of an annotated tag, if any. */
function readTagBody(tagName) {
  const contents = git("tag", "-l", "--format=%(contents)", tagName);
  if (!contents) return "";
  const [, ...rest] = contents.replace(/\r\n/g, "\n").split("\n");
  return rest.join("\n").trim();
}

/** Finds the latest v* tag reachable before the current release commit. */
function findPreviousTag(currentTag) {
  const tags = git("tag", "--merged", "HEAD", "--list", "v*", "--sort=-v:refname")
    .split("\n")
    .map((t) => t.trim())
    .filter(Boolean);
  return tags.find((t) => t !== currentTag) || "";
}

/** Fallback: builds a commit bullet list since `prevTag`, omitting version-bump noise. */
function buildCommitList(prevTag) {
  const range = prevTag ? `${prevTag}..HEAD` : "HEAD";
  const raw = git("log", "--no-merges", "--pretty=format:%s (%h)", range);
  const bullets = raw
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line && !/^chore:\s*bump version\b/i.test(line))
    .map((line) => `- ${line}`);
  return bullets.length ? `### 更新内容 / What's Changed\n${bullets.join("\n")}` : "";
}

const prevTag = findPreviousTag(tag);
const notes = readChangelogSection(version) || readTagBody(tag) || buildCommitList(prevTag);

const parts = [];
if (notes) parts.push(notes);
if (prevTag && !notes.includes(`/compare/${prevTag}...${tag}`)) {
  parts.push(`**Full Changelog**: https://github.com/${REPO}/compare/${prevTag}...${tag}`);
}
parts.push(
  [
    "---",
    "SSolver 构建产物：",
    "- Linux：`.deb` / `.rpm` / `.AppImage`",
    "- Windows：`.msi` / `-setup.exe`",
    "",
    "Wayland 下请在「设置」面板底部复制带访问令牌的 curl 命令绑定系统快捷键。",
  ].join("\n"),
);

const body = parts.join("\n\n");

if (process.env.GITHUB_OUTPUT) {
  const delimiter = `EOF_${crypto.randomBytes(8).toString("hex")}`;
  fs.appendFileSync(process.env.GITHUB_OUTPUT, `body<<${delimiter}\n${body}\n${delimiter}\n`);
} else {
  process.stdout.write(`${body}\n`);
}
