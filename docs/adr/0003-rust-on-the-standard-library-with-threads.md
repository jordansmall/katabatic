---
status: accepted
---

# Katabatic is written in Rust on the standard library, with threads

Katabatic is a long-lived, unattended program that supervises many Children at
once and holds every Project's credentials. It is written in Rust, although
spindrift is Go, because the compiler refuses data races and unhandled states
in exactly the concurrent state handling a scheduler gets wrong, and because a
Rust program has no runtime start-up during which a stop signal can kill a
program that has just replaced itself. Nothing in spindrift is importable and
the seam is JSON records pinned by fixtures, so sharing a language with it
would have bought little.

It is built against the standard library, with operating-system threads and no
async runtime. The starting dependencies are `libc`, for system calls the
standard library does not expose, and `serde` with `serde_json`. `rusqlite`
joined them for the Events database (ADR 0009). Any further dependency needs
its reason stated in the change that adds it.

The scheduling core takes events and returns actions and never waits. All
waiting, on Children, pipes, timers and signals, lives at the edges, which send
the core messages.

## Considered Options

- **Go on its standard library alone.** No dependencies at all, built-in
  timeouts and cancellation, and one language across both repositories. Given
  up for the compiler's guarantees: in Go a data race is found only when a test
  triggers it, and a forgotten state falls through silently.
- **Rust with an async runtime.** Makes timeouts and cancellation one-liners,
  but brings some tens of outside packages into a program that handles
  credentials, adds blocking-in-async and cancellation bugs the compiler does
  not catch, and still needs blocking system calls for the lock, the Handoff
  and Children inherited across it.
- **A scripting language.** Poor at the hard parts: descriptors inherited
  across a replacement, signals, and long-lived concurrent supervision.

## Consequences

- With a Pool of a few to a few dozen Slots, a thread per waiting thing costs
  nothing noticeable. Cancelling a blocked wait is clumsier than under async,
  and is done by the core acting on the thing waited for.
- Dates and the Dashboard's web server are written by hand where a library
  would otherwise be imported.
- The core-and-edges rule keeps a later move to async contained to the edges,
  and makes the scheduler testable without starting a process.
- The Dashboard is a separate program and may adopt an async web stack by
  itself, under the stated-reason rule, without touching Katabatic.
