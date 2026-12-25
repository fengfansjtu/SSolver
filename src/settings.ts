import type { AppConfig } from "./types";

export interface Bounds {
  min: number;
  max: number;
}

export const HTTP_PORT_BOUNDS: Bounds = { min: 1, max: 65535 };
/** As enforced by the backend. */
export const CLI_TIMEOUT_BOUNDS: Bounds = { min: 60, max: 3600 };

/** Corrects the value of a number input, where 0 stands for an empty one. */
export function withinBounds(value: number, { min, max }: Bounds, emptyValue: number): number {
  return value ? Math.min(max, Math.max(min, value)) : emptyValue;
}

/**
 * The settings as they may be sent to the backend. Number inputs correct themselves when they lose
 * the focus, but whether that comes before the click on a button is up to the web view.
 */
export function normalizeSettings(draft: AppConfig, saved: AppConfig): AppConfig {
  return {
    ...draft,
    http_port: withinBounds(draft.http_port, HTTP_PORT_BOUNDS, saved.http_port),
    cli_timeout_secs: withinBounds(
      draft.cli_timeout_secs,
      CLI_TIMEOUT_BOUNDS,
      saved.cli_timeout_secs,
    ),
  };
}
