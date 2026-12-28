export type UiLanguage = "zh" | "en";

export interface AppConfig {
  api_base_url: string;
  api_key: string;
  model: string;
  api_proxy: string;
  language: string;
  capture_mode: "active_monitor" | "all_monitors" | string;
  hotkey_solve: string;
  hotkey_append: string;
  hotkey_toggle: string;
  hotkey_click_through: string;
  http_port: number;
  extra_instruction: string;
  always_on_top: boolean;
  window_opacity: number;
  click_through: boolean;
  http_token: string;
  provider: "openai" | "agy_cli" | "claude_cli" | "codex_cli" | string;
  agy_cli_path: string;
  agy_model: string;
  agy_proxy: string;
  claude_cli_path: string;
  claude_model: string;
  claude_proxy: string;
  codex_cli_path: string;
  codex_model: string;
  codex_proxy: string;
  cli_timeout_secs: number;
  exclude_from_capture: boolean;
  check_updates: boolean;
  /** Language of the interface and of the answers; `language` is the programming language. */
  ui_language: "auto" | UiLanguage | string;
}

export type CliProvider = "agy_cli" | "claude_cli" | "codex_cli";

/** A model offered by a local CLI; `id` is what gets passed to its `--model` option. */
export interface CliModelInfo {
  id: string;
  label: string;
}

export interface SessionInfo {
  os: string;
  session_type: string;
  desktop: string;
  global_shortcut_supported: boolean;
  /** What the hotkeys that work are for: "solve", "append", "toggle", "click_through". */
  registered_hotkeys: string[];
  hotkey_warnings: string[];
  /** Port the local HTTP API listens on right now; null if it could not be opened. */
  http_port: number | null;
  config_path: string;
  has_env_api_key: boolean;
  config_warning: string | null;
  agy_available: boolean;
  agy_resolved_path: string | null;
  claude_available: boolean;
  claude_resolved_path: string | null;
  codex_available: boolean;
  codex_resolved_path: string | null;
  /** The language in use, whatever the setting says. */
  ui_language: UiLanguage;
}

/** A released version that is newer than the running one. */
export interface UpdateInfo {
  version: string;
  /** False if the program was not installed from a package and can only be updated by hand. */
  installable: boolean;
}

export interface UpdateProgressEvent {
  /** Downloaded part of the package; null if its size is unknown. */
  percent: number | null;
}

/** A screenshot as the UI sees it; the full picture stays in the backend. */
export interface ShotPreview {
  thumbnail_url: string;
  width: number;
  height: number;
  monitor_label: string;
}

export type SolveState = "idle" | "capturing" | "streaming" | "done" | "error";

export interface SolveStatusEvent {
  request_id: number;
  state: SolveState;
  language: string;
  error: string | null;
}

export interface SolveChunkEvent {
  request_id: number;
  seq: number;
  kind: "content" | "reasoning";
  delta: string;
}

export interface ClickThroughEvent {
  enabled: boolean;
}

export interface HeightModeEvent {
  /** True while the window keeps the height the user dragged it to. */
  manual: boolean;
}

export interface ConversationTurn {
  user_text: string | null;
  answer: string;
  reasoning: string;
}

/** Snapshot of the current question's screenshots and conversation turns ("shots-updated"); `version` only grows. */
export interface ShotsUpdatedEvent {
  version: number;
  /** Screenshots for the current question; "Regenerate" and language switches re-send these, and append/follow-up keeps them. */
  solved: ShotPreview[];
  /** Completed turns prior to the active turn. */
  history: ConversationTurn[];
  /** User prompt of the active (latest) turn, if any. */
  active_user_text: string | null;
}

export const SUPPORTED_LANGUAGES = [
  "C++",
  "Python",
  "Java",
  "Go",
  "Rust",
  "TypeScript",
] as const;

/** Offered until the CLI itself has been asked for its models, or when that fails. */
export const FALLBACK_CLI_MODELS: Record<CliProvider, CliModelInfo[]> = {
  agy_cli: [
    { id: "gemini-4-hydrogen-medium", label: "Gemini 4 Hydrogen (Medium)" },
    { id: "gemini-4-hydrogen-low", label: "Gemini 4 Hydrogen (Low)" },
    { id: "gemini-4-hydrogen-high", label: "Gemini 4 Hydrogen (High)" },
    { id: "gemini-4-carbon-medium", label: "Gemini 4 Carbon (Medium)" },
    { id: "gemini-4-carbon-high", label: "Gemini 4 Carbon (High)" },
    { id: "gemini-4-neon-medium", label: "Gemini 4 Neon (Medium)" },
    { id: "gemini-4-neon-high", label: "Gemini 4 Neon (High)" },
  ],
  claude_cli: [
    { id: "sonnet", label: "Sonnet" },
    { id: "opus", label: "Opus" },
    { id: "haiku", label: "Haiku" },
  ],
  codex_cli: [
    { id: "gpt-6.2-sol", label: "GPT-6.2-Sol" },
    { id: "gpt-6.3-astra", label: "GPT-6.3-Astra" },
    { id: "gpt-6.1-terra", label: "GPT-6.1 Terra" },
  ],
};
