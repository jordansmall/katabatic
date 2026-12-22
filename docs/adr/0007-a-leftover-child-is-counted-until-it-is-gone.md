---
status: accepted
---

# A leftover Child is aborted at start and counted until it is gone

When a Katabatic dies without a Handoff, the next one to start finds the
Children it left, asks each to drain and then to abort, and waits up to
`child.abortWait`. A Child still alive when the wait ends, a leftover Child, is
never killed. Katabatic goes on and counts it as a running Child: it holds its
Slot and counts for its Project against the Pool, the Project's share and its
Cap until its launcher is gone. It is sent nothing beyond the two stop
requests it already had.

This keeps a Child from ever running uncounted against the Pool, which is
decision 6 of #10, past the end of the wait. A Child is a launcher, and
killing one leaves the Boxes it started running with no launcher to end them.
The wait is how long Katabatic gives a Child to stop cleanly, and a Child that
needs longer is still doing work that is the operator's to see ended, not
Katabatic's to cut short.

## Considered Options

- **Kill the Child once the wait ends.** Frees its Slot at once, but a launcher
  killed this way leaves its Boxes behind, running and holding what they
  hold, with nothing counting them.
- **Forget the Child and start as if it were gone.** Simplest, but its Slot is
  taken twice: the Child runs uncounted against the Pool, which breaks
  decision 6 of #10, and the host can run more than the Pool allows.

## Consequences

- A leftover is not this process's child, so its exit status cannot be
  collected. Katabatic checks every `child.leftoverCheckInterval` whether its
  launcher is gone, and its end counts neither for nor against its Project's
  Backing off.
- A Slot can stay held for as long as a leftover lives, so a Project may start
  fewer Children than it has Demand for. This is the cost accepted.
- The program does not replace itself after an Apply while a leftover is held,
  since the new build would run its own Children beside it uncounted. It
  replaces itself once the last one is gone.
- Stopping does not wait for a leftover. Its record is kept, so the next start
  finds it and asks it to abort again.
