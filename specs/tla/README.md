# Models of loadr in TLA+

The parts where the order of events matters, checked in every order they can happen in.

```sh
specs/tla/run.sh               # all of them; needs Java 11 or newer
specs/tla/run.sh Coordination  # one
```

| Model | Of | What always holds |
|---|---|---|
| `Coordination` | controller and agents, `crates/loadr-agent` | A run ends, passes only if it was earned, and keeps its result; agents get free and hear a stop, whenever connections break or agents restart or vanish |
| `Engine` | the life of a test, `loadr-core/src/engine.rs` | No load before the start or after `teardown()`, which runs once; a stop or an abort always ends the test, also a paused one |
| `SharedIterations` | VUs that share iterations, `loadr-core/src/executor.rs` | Each iteration is run once, however VUs get in each other's way |
| `Partition` | a test divided between agents, the same file | Nothing is lost or doubled, the parts are even, numbers are unique |
| `ServiceFaults` | faults in a Kubernetes service, `crates/loadr-kube/src/chaos.rs` | The service works at each step, and `clean` finds all that a crash can leave |
| `Operator` | the Kubernetes operator, `operator.rs` there | A test is started once, never without its agents, and gets the right result |
| `IssuerFetch` | certificates of issuers, `loadr-protocols/src/certs.rs` | One connection fetches, and none that waits for it fails |

## Broken on purpose

Each configuration in `broken/` leaves out one part of a design, and `run.sh` insists that
TLC refutes it. So the properties are known to notice something. Most of these were bugs
in loadr that the models found or explained: `Coordination.*` (played against the real
controller and agent in `crates/loadr-agent/tests/reconnect.rs`), `Engine.deaf-while-held`
and `IssuerFetch.lock-later`.

## What this does not show

- A model is not the code. Whoever changes one of these files changes its model too.
- The bounds are small: two agents and two failures, two or three VUs, tests divided by up to 8.
- `Coordination` has one run, and a controller that does not restart: its runs are only in
  memory. Metrics that are on their way when a connection breaks are lost, so a run that
  had to reconnect may count a little less than it sent.
- `Operator.two` is for the moment in which two operators work. A second one may then leave
  agents behind, which is why the manifest replaces the old one before it starts the new.
- Times are not modelled, only what comes before what.
