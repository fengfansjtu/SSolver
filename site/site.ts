import { FOLLOW_UP, type Locale } from "./answers";
import type { DemoOverlay } from "./bridge";

const RELEASES = "https://github.com/fengfansjtu/SSolver/releases";
const RELEASE_API = "https://api.github.com/repos/fengfansjtu/SSolver/releases/latest";
const locale: Locale = document.documentElement.lang === "en" ? "en" : "zh";
const TEXT = {
  zh: { windows: "下载 Windows 版", linux: "下载 Linux 版", comma: "，" },
  en: { windows: "Download for Windows", linux: "Download for Linux", comma: ", " },
}[locale];

/** Room kept between the overlay and the edge of the demo's screen. */
const MARGIN = 16;
const MENUBAR = 38;

const byId = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const wait = (ms: number) => new Promise((resolve) => window.setTimeout(resolve, ms));

const screenEl = byId("screen");
const problem = byId("problem");
const frame = byId<HTMLIFrameElement>("overlay");
const shutter = byId("shutter");
/** The same width as in site.css. */
const stacked = window.matchMedia("(max-width: 820px)");
const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)");

// --- Demo ---------------------------------------------------------------------------------------

type Action = "solve" | "append" | "toggle" | "click-through" | "ask";

const HOTKEYS: Record<string, Action> = {
  KeyS: "solve",
  KeyA: "append",
  KeyH: "toggle",
  KeyT: "click-through",
};

let overlay: DemoOverlay | null = null;
let userHasActed = false;

function setAway(away: boolean) {
  frame.classList.toggle("away", away);
}

function run(action: Action) {
  if (!overlay) return;
  if (action === "toggle") {
    setAway(!frame.classList.contains("away"));
    return;
  }
  setAway(false);
  if (action === "solve") overlay.solve();
  else if (action === "append") overlay.append();
  else if (action === "ask") overlay.ask(FOLLOW_UP[locale]);
  else overlay.toggleClickThrough();
}

/** On a small display the demo may be far from the button that was pressed. */
function showScreen() {
  const { top, bottom } = screenEl.getBoundingClientRect();
  const visible = Math.min(bottom, window.innerHeight) - Math.max(top, 0);
  if (visible < screenEl.offsetHeight * 0.6) screenEl.scrollIntoView({ block: "center" });
}

function press(action: Action) {
  userHasActed = true;
  showScreen();
  run(action);
}

function onHotkey(e: KeyboardEvent): boolean {
  if (!e.altKey || !e.shiftKey || e.ctrlKey || e.metaKey) return false;
  const action = HOTKEYS[e.code];
  if (!action) return false;
  if (!e.repeat) {
    void tapKeys(action);
    press(action);
  }
  return true;
}

/** Pushes the keycaps of an action down for a moment. */
async function tapKeys(action: Action, stagger = 0) {
  const keys = [...document.querySelectorAll(`.combo[data-action="${action}"] kbd`)];
  for (const key of keys) {
    key.classList.add("down");
    if (stagger) await wait(stagger);
  }
  window.setTimeout(() => keys.forEach((key) => key.classList.remove("down")), 160);
}

/** Moves the overlay, keeping it on the demo's screen. */
function place(left: number, top: number) {
  const maxLeft = screenEl.clientWidth - frame.offsetWidth;
  const maxTop = screenEl.clientHeight - frame.offsetHeight;
  frame.style.left = `${Math.max(0, Math.min(maxLeft, left))}px`;
  frame.style.top = `${Math.max(MENUBAR, Math.min(maxTop, top))}px`;
  frame.style.right = frame.style.bottom = "auto";
}

window.demoHost = {
  ready(controls) {
    overlay = controls;
    void playOnce();
  },
  // Where the overlay lies on top of the problem, the beginning of the problem stays visible.
  maxHeight: () => screenEl.clientHeight - (stacked.matches ? 250 : MENUBAR + 2 * MARGIN),
  setHeight(height) {
    frame.style.height = `${Math.min(height, this.maxHeight())}px`;
    if (frame.style.top) place(frame.offsetLeft, frame.offsetTop);
  },
  setOpacity(opacity) {
    frame.style.opacity = String(opacity);
  },
  setClickThrough(enabled) {
    frame.classList.toggle("click-through", enabled);
  },
  hide: () => setAway(true),
  async capture(page) {
    setAway(true);
    problem.scrollTo({
      top: page === 1 ? 0 : problem.scrollHeight,
      behavior: reducedMotion.matches ? "auto" : "smooth",
    });
    await wait(page === 1 ? 120 : 450);
    shutter.classList.remove("fire");
    void shutter.offsetWidth; // restarts the animation
    shutter.classList.add("fire");
    await wait(380);
    setAway(false);
  },
  startDragging() {
    // The pressed mouse belongs to the iframe until it is released, wherever it goes.
    const inner = frame.contentWindow!;
    const { offsetLeft, offsetTop } = frame;
    let start: MouseEvent | null = null;
    const move = (e: MouseEvent) => {
      start ??= e;
      place(offsetLeft + e.screenX - start.screenX, offsetTop + e.screenY - start.screenY);
    };
    const stop = () => {
      inner.removeEventListener("mousemove", move);
      inner.removeEventListener("mouseup", stop);
    };
    inner.addEventListener("mousemove", move);
    inner.addEventListener("mouseup", stop);
  },
  hotkey: onHotkey,
};

/** Solves the problem once, when the demo first comes into view, unless the visitor was faster. */
async function playOnce() {
  await new Promise<void>((resolve) => {
    const observer = new IntersectionObserver(
      ([entry]) => {
        if (!entry.isIntersecting) return;
        observer.disconnect();
        resolve();
      },
      { threshold: 0.5 },
    );
    observer.observe(screenEl);
  });
  await wait(1200);
  if (userHasActed) return;
  await tapKeys("solve", reducedMotion.matches ? 0 : 140);
  if (!userHasActed) run("solve");
}

window.addEventListener("keydown", (e) => {
  if (onHotkey(e)) e.preventDefault();
});
for (const button of document.querySelectorAll<HTMLElement>("[data-action]")) {
  button.addEventListener("click", () => press(button.dataset.action as Action));
}
// A drag in a wider window may have left the overlay outside of a narrower one.
window.addEventListener("resize", () => {
  frame.style.left = frame.style.top = frame.style.right = frame.style.bottom = "";
});

frame.src = frame.dataset.src!;
frame.hidden = false;

// --- Downloads ----------------------------------------------------------------------------------

const onWindows = /Windows/.test(navigator.userAgent);
const onLinux = /Linux/.test(navigator.userAgent) && !/Android/.test(navigator.userAgent);
/** Ending of the package that the main button downloads; null where SSolver does not run. Few
 *  browsers name the Linux distribution, and most desktops are based on Debian. */
const mainPackage = onWindows
  ? "-setup.exe"
  : onLinux
    ? /Fedora|SUSE|Red Hat/i.test(navigator.userAgent)
      ? ".rpm"
      : ".deb"
    : null;
if (onWindows) byId("cta").textContent = TEXT.windows;
if (onLinux) byId("cta").textContent = `${TEXT.linux} ${mainPackage}`;

interface Release {
  tag_name: string;
  assets: { name: string; size: number }[];
}

/** GitHub's API allows few requests per IP address, which people behind a proxy often share. Then
 *  the web server says which release is the latest, only without the file sizes. */
async function latestRelease(): Promise<Release | null> {
  const fromApi = await fetch(RELEASE_API).catch(() => null);
  if (fromApi?.ok) return fromApi.json();
  const fromServer = await fetch("/latest-release");
  const tag = fromServer.ok && (await fromServer.text()).match(/\/releases\/tag\/(v[\w.-]+)$/);
  return tag ? { tag_name: tag[1], assets: [] } : null;
}

/** Points the links at the files of the latest release. Until then, or if this fails, they open its
 *  page. */
async function linkLatestRelease() {
  const release = await latestRelease();
  if (!release) return;
  const { tag_name: tag, assets } = release;
  byId("version").textContent = tag;
  for (const link of document.querySelectorAll<HTMLAnchorElement>("[data-asset]")) {
    const name = link.dataset.asset!.replace("{version}", tag.slice(1));
    const asset = assets.find((a) => a.name === name);
    if (assets.length && !asset) continue;
    link.href = `${RELEASES}/download/${tag}/${name}`;
    if (asset) {
      const size = asset.size / 1e6;
      link.querySelector("span")!.append(`${TEXT.comma}${size.toFixed(size < 10 ? 1 : 0)} MB`);
    }
    if (mainPackage && name.endsWith(mainPackage)) byId<HTMLAnchorElement>("cta").href = link.href;
  }
}

linkLatestRelease().catch(() => {});
