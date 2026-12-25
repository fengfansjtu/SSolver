/**
 * Whether the model service runs on this machine and so needs no API key. `is_local_endpoint` in
 * `src-tauri/src/llm.rs` has to agree.
 */
export function isLocalEndpoint(baseUrl: string): boolean {
  const trimmed = baseUrl.trim();
  let host: string;
  try {
    host = new URL(trimmed.includes("://") ? trimmed : `http://${trimmed}`).hostname;
  } catch {
    return false;
  }
  return (
    host === "localhost" ||
    host.endsWith(".localhost") ||
    /^127(\.\d+){3}$/.test(host) ||
    ["0.0.0.0", "[::1]", "[::]"].includes(host)
  );
}
