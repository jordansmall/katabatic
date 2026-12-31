/** A link to a page of another site: in a new tab, which the visually-hidden words say. */
export const ExternalLink = ({ href, text, ...rest }: { href: string; text: string; 'data-pr'?: string }) => (
  <a {...rest} href={href} target="_blank" rel="noopener noreferrer">
    {text}
    <span class="visually-hidden"> (opens in a new tab)</span>
  </a>
);
