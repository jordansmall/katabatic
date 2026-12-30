// The main of an address the Dashboard has no page for.

export const MissingMain = ({ heading, sentence }: { heading: string; sentence: string }) => (
  <main>
    <h1 tabIndex={-1}>{heading}</h1>
    <p>{sentence}</p>
  </main>
);
