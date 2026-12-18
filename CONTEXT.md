# Katabatic

Katabatic schedules work across several spindrift Consumers on one host. It
borrows spindrift's language wherever the concept is the same; this glossary
holds only what katabatic adds or narrows.

## Language

**Katabatic**:
The unattended driving loop one level above a spindrift Consumer: one process
on one host that owns the only Slots there and fills them from every managed
Consumer's work. Complementary to spindrift's own Daemon, which stays the
choice for a single Consumer.
_Avoid_: super-daemon, meta-daemon, orchestrator (spindrift's in-box review
role), supervisor.

**Slot**:
One unit of host-wide dispatch concurrency, held by Katabatic and shared by
every managed Consumer. A busy Slot holds exactly one child.
_Avoid_: worker, runner, per-project slot.

**Child**:
The single launcher invocation that fills a Slot, started on behalf of one
Consumer. Katabatic supervises it; it never runs a Box itself.
_Avoid_: runner (spindrift's Box isolation seam), job, worker.

**Runtime override**:
The host operator's choice of Box runtime, imposed on a managed Consumer whose
own flake declares a different one.
_Avoid_: runner override, runtime switch.
