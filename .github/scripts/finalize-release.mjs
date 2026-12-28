import fs from "node:fs";

const repo = process.env.GITHUB_REPOSITORY;
const token = process.env.GITHUB_TOKEN;
const apiBase = (process.env.GITHUB_API_URL || "https://api.github.com").replace(/\/$/, "");
if (!repo || !token) {
  throw new Error("GITHUB_REPOSITORY and GITHUB_TOKEN must be set");
}

const tauriConf = JSON.parse(fs.readFileSync("src-tauri/tauri.conf.json", "utf8"));
const version = process.env.RELEASE_VERSION || tauriConf.version;
const tag = `v${version}`;
const releaseBody = process.env.RELEASE_BODY || "";

const headers = {
  Authorization: `Bearer ${token}`,
  Accept: "application/vnd.github+json",
  "X-GitHub-Api-Version": "2022-11-28",
  "User-Agent": "ssolver-release-finalize",
};

async function ghJson(url, init = {}) {
  const res = await fetch(url, { ...init, headers: { ...headers, ...init.headers } });
  if (!res.ok) {
    throw new Error(`GitHub API ${init.method || "GET"} ${url} failed: ${res.status} ${await res.text()}`);
  }
  return res.status === 204 ? null : res.json();
}

// Draft releases are not returned by `/releases/tags/{tag}`; list releases instead.
const releases = await ghJson(`${apiBase}/repos/${repo}/releases?per_page=100`);
const candidates = releases.filter((r) => r.tag_name === tag);
const release = candidates.find((r) => r.draft) || candidates[0];
if (!release) {
  throw new Error(`Could not find release for tag ${tag}`);
}

const assets = release.assets || [];
const latestAsset = assets.find((a) => a.name === "latest.json");
if (!latestAsset) {
  throw new Error(`Refusing to remove .sig files: latest.json is missing from release ${tag}`);
}

// Draft asset downloads require hitting the API asset URL with octet-stream Accept header.
const latestRes = await fetch(latestAsset.url, {
  headers: { ...headers, Accept: "application/octet-stream" },
});
if (!latestRes.ok) {
  throw new Error(`Failed to fetch latest.json: ${latestRes.status} ${await latestRes.text()}`);
}
const latest = await latestRes.json();
if (latest.version !== version) {
  throw new Error(`Refusing to remove .sig files: latest.json version (${latest.version}) != ${version}`);
}
const platforms = Object.entries(latest.platforms || {});
if (platforms.length === 0) {
  throw new Error("Refusing to remove .sig files: latest.json has no platforms");
}
for (const [name, entry] of platforms) {
  if (!entry || typeof entry.signature !== "string" || !entry.signature.trim()) {
    throw new Error(`Refusing to remove .sig files: platform ${name} in latest.json has no signature`);
  }
}
console.log(`Verified latest.json (${latest.version}) with ${platforms.length} signed platform entries.`);

// Remove standalone .sig assets once latest.json embeds every platform signature.
const sigAssets = assets.filter((a) => a.name.endsWith(".sig"));
for (const asset of sigAssets) {
  await ghJson(`${apiBase}/repos/${repo}/releases/assets/${asset.id}`, {
    method: "DELETE",
  });
  console.log(`Removed ${asset.name}`);
}

// Ensure existing draft releases also receive the generated release notes.
if (releaseBody.trim() && release.body !== releaseBody) {
  await ghJson(`${apiBase}/repos/${repo}/releases/${release.id}`, {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ body: releaseBody }),
  });
  console.log(`Updated release notes for ${tag}.`);
}

const remaining = assets.filter((a) => !a.name.endsWith(".sig")).map((a) => a.name);
console.log(`Remaining assets (${remaining.length}): ${remaining.join(", ")}`);
