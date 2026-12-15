export interface AppConfig {
  api_base_url: string;
  api_key: string;
  model: string;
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
  provider: "openai" | "agy_cli" | string;
  agy_cli_path: string;
  agy_model: string;
}

export interface AgyModelInfo {
  id: string;
  label: string;
}

export interface SessionInfo {
  os: string;
  session_type: string;
  desktop: string;
  global_shortcut_supported: boolean;
  registered_hotkeys: string[];
  hotkey_warnings: string[];
  http_port: number;
  config_path: string;
  has_env_api_key: boolean;
  config_warning: string | null;
  agy_available: boolean;
  agy_resolved_path: string | null;
}

export interface CapturedImage {
  data_url: string;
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

/** Snapshot of both screenshot lists ("shots-updated"); `version` only grows. */
export interface ShotsUpdatedEvent {
  version: number;
  /** Appended, not sent yet: the next solve (or "发送追加") sends them. */
  pending: CapturedImage[];
  /** Sent with the most recent solve; "重生成" re-sends exactly these. */
  solved: CapturedImage[];
  error: string | null;
}

export const SUPPORTED_LANGUAGES = [
  "C++",
  "Python",
  "Java",
  "Go",
  "Rust",
  "TypeScript",
] as const;

export const DEFAULT_AGY_MODELS: AgyModelInfo[] = [
  { id: "gemini-4-hydrogen-medium", label: "Gemini 4 Hydrogen (Medium)" },
  { id: "gemini-4-hydrogen-low", label: "Gemini 4 Hydrogen (Low)" },
  { id: "gemini-4-hydrogen-high", label: "Gemini 4 Hydrogen (High)" },
  { id: "gemini-4-carbon-medium", label: "Gemini 4 Carbon (Medium)" },
  { id: "gemini-4-carbon-high", label: "Gemini 4 Carbon (High)" },
  { id: "gemini-4-neon-medium", label: "Gemini 4 Neon (Medium)" },
  { id: "gemini-4-neon-high", label: "Gemini 4 Neon (High)" },
];
