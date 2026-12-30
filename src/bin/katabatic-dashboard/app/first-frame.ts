// Runs as a blocking classic script in the app page's head, so the reader's Look and theme are on
// `<html>` before the first frame. It only reads storage: choosing is the app's job.

import { applyToRoot, remembered } from './data/appearance.ts';
import { appearance, rootAttributes } from './meaning/appearance.ts';

const asked = /(?:^|[?&])look=([^&]*)/.exec(location.search)?.[1] ?? null;
applyToRoot(rootAttributes(appearance(asked, remembered(), document.documentElement.dataset.defaultLook)));
