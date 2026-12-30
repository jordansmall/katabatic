// The thin bar across the top of the page while a page that was asked for is still on its way.

/** Hidden from assistive technology: the change itself is announced by the focus landing on the new heading. */
export const Progress = ({ on }: { on: boolean }) => (on ? <div class="progress" aria-hidden="true" /> : null);
