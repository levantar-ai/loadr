------------------------------- MODULE Engine -------------------------------
(* The life of a test in one process (crates/loadr-core/src/engine.rs): VUs load their
   script, the clock starts once nobody holds the test, and it ends by itself, by a stop,
   a kill, or an abort (a threshold with abort_on_fail, or a script). *)
EXTENDS Naturals, FiniteSets

CONSTANTS VUs,
          Endless,        \* It only ends when it is told to
          AbortWhileHeld, \* An abort also counts while the test waits to be resumed
          StopEndsPause   \* A VU that waits for the end of a pause hears a stop

VARIABLES phase, vu, paused, soft, hard, abort, result, teardowns
vars == <<phase, vu, paused, soft, hard, abort, result, teardowns>>

Init ==
  /\ phase = "loading" /\ vu = [v \in VUs |-> "loading"]
  /\ paused \in BOOLEAN /\ soft = FALSE /\ hard = FALSE
  /\ abort = FALSE /\ result = "none" /\ teardowns = 0

Vu(v, from, to) == vu[v] = from /\ vu' = [vu EXCEPT ![v] = to]
Rest == UNCHANGED <<phase, paused, soft, hard, abort, result, teardowns>>

Load(v) == Vu(v, "loading", "ready") /\ Rest
Begin(v) == phase = "on" /\ ~soft /\ Vu(v, "ready", "idle") /\ Rest
GiveUp(v) == soft /\ Vu(v, "ready", "over") /\ Rest
Iterate(v) == ~soft /\ ~paused /\ Vu(v, "idle", "busy") /\ Rest
Finish(v) == Vu(v, "busy", "idle") /\ Rest
Leave(v) == ((soft /\ (StopEndsPause \/ ~paused)) \/ hard \/ ~Endless) /\ Vu(v, "idle", "over") /\ Rest
Cancel(v) == hard /\ Vu(v, "busy", "over") /\ Rest

Engine(from, to) == phase = from /\ phase' = to
AllOver == \A v \in VUs : vu[v] = "over"

Loaded ==
  /\ Engine("loading", "held") /\ \A v \in VUs : vu[v] # "loading"
  /\ UNCHANGED <<vu, paused, soft, hard, abort, result, teardowns>>

StartClock ==
  /\ Engine("held", "on") /\ (~paused \/ soft \/ (AbortWhileHeld /\ abort))
  /\ UNCHANGED <<vu, paused, soft, hard, abort, result, teardowns>>

HearAbort ==
  /\ phase = "on" /\ abort /\ ~soft /\ soft' = TRUE
  /\ UNCHANGED <<phase, vu, paused, hard, abort, result, teardowns>>

(* The graceful stop of the scenarios, and the safety net of 35 s. *)
Deadline ==
  /\ phase = "on" /\ soft /\ ~hard /\ hard' = TRUE
  /\ UNCHANGED <<phase, vu, paused, soft, abort, result, teardowns>>

Teardown ==
  /\ Engine("on", "teardown") /\ AllOver /\ teardowns' = teardowns + 1
  /\ result' = IF abort THEN "aborted" ELSE IF soft THEN "stopped" ELSE "finished"
  /\ UNCHANGED <<vu, paused, soft, hard, abort>>

Report ==
  /\ Engine("teardown", "over")
  /\ UNCHANGED <<vu, paused, soft, hard, abort, result, teardowns>>

Stop == ~soft /\ soft' = TRUE /\ UNCHANGED <<phase, vu, paused, hard, abort, result, teardowns>>
Kill == ~hard /\ soft' = TRUE /\ hard' = TRUE
        /\ UNCHANGED <<phase, vu, paused, abort, result, teardowns>>
Pause(on) == paused # on /\ paused' = on
             /\ UNCHANGED <<phase, vu, soft, hard, abort, result, teardowns>>
(* Thresholds also see the requests of setup(), so it can come before the start. *)
Abort == ~abort /\ abort' = TRUE
         /\ UNCHANGED <<phase, vu, paused, soft, hard, result, teardowns>>

Step(v) == Load(v) \/ Begin(v) \/ GiveUp(v) \/ Iterate(v) \/ Finish(v) \/ Leave(v) \/ Cancel(v)
Next == \/ \E v \in VUs : Step(v)
        \/ Loaded \/ StartClock \/ HearAbort \/ Deadline \/ Teardown \/ Report
        \/ Stop \/ Kill \/ Pause(TRUE) \/ Pause(FALSE) \/ Abort

Spec == /\ Init /\ [][Next]_vars
        /\ WF_vars(Loaded) /\ SF_vars(StartClock) /\ WF_vars(HearAbort)
        /\ WF_vars(Deadline) /\ WF_vars(Teardown) /\ WF_vars(Report)
        /\ \A v \in VUs : /\ WF_vars(Load(v)) /\ SF_vars(Begin(v)) /\ WF_vars(GiveUp(v))
                          /\ WF_vars(Finish(v)) /\ SF_vars(Leave(v)) /\ WF_vars(Cancel(v))

TypeOK == /\ phase \in {"loading", "held", "on", "teardown", "over"}
          /\ vu \in [VUs -> {"loading", "ready", "idle", "busy", "over"}]
          /\ result \in {"none", "aborted", "stopped", "finished"}
(* No load before all VUs are ready and the clock runs, and none after teardown(). *)
LoadOnlyWhileOn == (\E v \in VUs : vu[v] \in {"idle", "busy"}) => phase = "on"
NobodyBeginsUnready == phase = "on" => \A v \in VUs : vu[v] # "loading"
TeardownOnce == teardowns = IF phase \in {"teardown", "over"} THEN 1 ELSE 0
(* No iteration begins during a pause. *)
PauseHolds == [][\A v \in VUs : vu[v] = "idle" /\ vu'[v] = "busy" => ~paused]_vars
(* "Finished" is only said of a test that nobody has cut short. *)
ResultHonest == [][phase = "on" /\ phase' = "teardown" =>
                     (result' = "finished" <=> ~soft /\ ~abort)]_vars
StopsWhenTold == soft ~> phase = "over"
(* Only an iteration that runs may take the time until the deadline. *)
NobodyIdlesOn == \A v \in VUs : soft /\ vu[v] = "idle" => ENABLED Leave(v)
AbortsWhenTold == abort ~> phase = "over"
EndsUnlessHeld == ~Endless => ((<>[]~paused) => <>(phase = "over"))
=============================================================================
