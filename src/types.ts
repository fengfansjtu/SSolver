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
}

export interface CapturedImage {
  data_url: string;
  width: number;
  height: number;
  monitor_label: string;
}

export type SolveState = "idle" | "capturing" | "streaming" | "done" | "error";

export interface SolveStatusEvent {
  state: SolveState;
  screenshots: CapturedImage[];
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

export interface QueueUpdatedEvent {
  screenshots: CapturedImage[];
}

export const SUPPORTED_LANGUAGES = [
  "C++",
  "Python",
  "Java",
  "Go",
  "Rust",
  "TypeScript",
] as const;
