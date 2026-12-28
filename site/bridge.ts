/** What the page offers the demo overlay, which runs in an iframe as `window.parent.demoHost`. */
export interface DemoHost {
  /** The overlay is listening for events and can be controlled through `overlay`. */
  ready(overlay: DemoOverlay): void;
  /** Tallest the overlay may get before its content scrolls. */
  maxHeight(): number;
  setHeight(height: number): void;
  setOpacity(opacity: number): void;
  setClickThrough(enabled: boolean): void;
  hide(): void;
  /** Hides the overlay, "captures" the problem behind it and shows the overlay again. */
  capture(page: number): Promise<void>;
  startDragging(): void;
  /** A key pressed while the overlay has the focus. True if it was one of the hotkeys. */
  hotkey(e: KeyboardEvent): boolean;
}

/** What the page can ask of the demo overlay. */
export interface DemoOverlay {
  solve(): void;
  append(): void;
  toggleClickThrough(): void;
  ask(question: string): void;
}

declare global {
  interface Window {
    demoHost?: DemoHost;
  }
}
