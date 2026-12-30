// Puts text on the clipboard, which only a secure origin has; anywhere else the text stays selectable.

type Clipboard = { writeText(text: string): Promise<void> };

/** Whether `text` reached `clipboard`; a missing or refusing one is no copy, not an error. */
export async function copyText(clipboard: Clipboard | undefined, text: string): Promise<boolean> {
  if (clipboard === undefined) return false;
  try {
    await clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}
