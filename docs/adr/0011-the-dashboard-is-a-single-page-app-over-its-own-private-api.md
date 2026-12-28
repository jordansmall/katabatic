---
status: accepted
---

# The Dashboard is a single-page app over its own private API

The Dashboard is a single-page app. It is served by the Dashboard program and
reads typed facts from an API of the program's own, under `/api/v0`. The app
owns every word the Dashboard shows: sentences, times, durations and the
reasons a Project is Held. The API carries facts only, answered from the Read
model (ADR 0009) and the tolerant status reader. It is private to the app until
a second client appears. Then it becomes `v1` and a Published surface. A
hand-maintained OpenAPI document describes it from `v0`, and is checked against
fixtures the API's own code writes. No code is generated from it.

The app replaces the server's pages one page at a time, in the order of
[spec #610](https://github.com/jordansmall/katabatic/issues/610). Moved and
unmoved pages are served side by side until the last has moved.

Every page arrives with the Live view inlined as inert data, so the first frame
is drawn in one round trip. The visible page polls about once a second. Each
live resource carries a version covering every input it reads, so an unchanged
answer is empty. Connections are kept alive with a short idle timeout.
Navigation holds the current page until the next is ready. A Request is shown
as pending from the click until Katabatic's answer arrives. When a new build
takes over, an open page reloads at the next moment that loses nothing.

The choice is driven by how the Dashboard is mostly used. It is reached over an
SSH tunnel, and may later be reached through an ingress and an authenticating
proxy. There every round trip costs real time, and a page that reloads, or
re-sends itself every few seconds, feels broken.

## Considered Options

- **Keep the server's pages and improve the refresh.** Smallest change, but the
  page script would keep re-fetching whole pages and repairing focus, open
  disclosures, typed text and scroll after each swap. Every action and link
  would stay a full page load. Given up because the repair work grows with
  every part of the page and still cannot make navigation instant.
- **Keep the server's pages as a fallback beside the app.** No real audience:
  the Dashboard is always read in a full browser. Every wording change would be
  made twice.
- **Server-rendered first page, taken over by the app.** Pays off only with the
  same renderer on both sides, which a Rust server and a browser app do not
  share.
- **Wording in the API.** Sentences carry links and times, so the API would
  have to carry markup or invent a format for it, and every wording change
  would become an API question.
- **Server-sent events now.** About 0.25 s instead of about 0.5 s for changes
  the operator did not make. It needs long-lived exceptions to the server's
  timeouts and reconnection across a build swap, and buffering turned off at
  every proxy hop. Deferred. The versions are designed so that push can be
  added later without changing anything else.
- **Generating the app's types from Rust or from an OpenAPI document.** See ADR
  0012.

## Consequences

- The Dashboard program keeps its listener, its rules for actions and its State
  root reads. Katabatic still never listens.
- The API is not a Published surface. Its shape may change in any release until
  it becomes `v1`.
- Each resource is described twice, in Rust and in TypeScript. Golden fixtures
  written by the API's code keep the two in step, together with decoders tested
  against them and the OpenAPI document checked against them.
- The app decodes every response before anything draws it. So a shape it does
  not know, including one from a newer build after a build swap, is caught and
  not drawn.
- Time zones are the browser's own, and the server no longer words any time.
- The Dashboard's tests are reorganised by layer. A moved page's old tests are
  each either moved or listed as dropped.
- Changes the operator did not make appear within about a second, not at once.
  That is the cost accepted for keeping every request short.
