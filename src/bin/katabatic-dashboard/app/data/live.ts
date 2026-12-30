// The Live view the server inlined in the page, decoded as the API's own answer is.

import { decodeLive, type Live } from '../meaning/live.ts';

/** `null` when the page carries none, or one this build does not understand: the header then leaves its age out. */
export function readLive(text: string | null): Live | null {
  if (text === null) return null;
  try {
    return decodeLive(JSON.parse(text));
  } catch {
    return null;
  }
}
