/**
 * Warnings for options the SDK accepts but the server does not support.
 *
 * Messages are built only from fixed strings written in this SDK. Never pass a
 * caller-supplied value (API key, URL, query, ...) to these helpers.
 */
const warned = new Set<string>();

/** Warn once per option name. Uses `console.warn`, so it works in Node and browsers. */
export function warnUnsupported(option: string, detail = ""): void {
  if (warned.has(option)) return;
  warned.add(option);
  console.warn(
    `[engram-client] ${option} is not supported by the server and was not sent.` +
      (detail ? ` ${detail}` : "")
  );
}

/** Forget which warnings were already emitted (for tests). */
export function resetUnsupportedWarnings(): void {
  warned.clear();
}
