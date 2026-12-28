-------------------------- MODULE SharedIterations --------------------------
(* The VUs of a scenario that share a number of iterations (run_iterations in
   crates/loadr-core/src/executor.rs). Each one takes an iteration from the counter with
   a compare-exchange that may fail for no reason, waits while the test is paused, and
   runs it. A graceful stop lets it finish, a hard one does not. *)
EXTENDS Naturals, FiniteSets

CONSTANTS VUs, Iterations,
          Atomic  \* FALSE: read and write are two steps, which has to break the budget

VARIABLES left, at, saw, ran, dropped, paused, soft, hard
vars == <<left, at, saw, ran, dropped, paused, soft, hard>>

Init ==
  /\ left = Iterations /\ ran = 0 /\ dropped = 0
  /\ at = [v \in VUs |-> "top"] /\ saw = [v \in VUs |-> 0]
  /\ paused = FALSE /\ soft = FALSE /\ hard = FALSE

Goto(v, place) == at' = [at EXCEPT ![v] = place]

Look(v) ==
  /\ at[v] = "top"
  /\ IF soft \/ hard \/ left = 0 THEN Goto(v, "over") /\ UNCHANGED saw
                                 ELSE Goto(v, "claim") /\ saw' = [saw EXCEPT ![v] = left]
  /\ UNCHANGED <<left, ran, dropped, paused, soft, hard>>

Claim(v) ==
  /\ at[v] = "claim"
  /\ IF ~Atomic \/ left = saw[v]
       THEN left' = saw[v] - 1 /\ Goto(v, "claimed") /\ UNCHANGED saw
       ELSE /\ UNCHANGED left
            /\ saw' = [saw EXCEPT ![v] = left]
            /\ IF left = 0 THEN Goto(v, "over") ELSE UNCHANGED at
  /\ UNCHANGED <<ran, dropped, paused, soft, hard>>

(* wait_unpaused: only the hard stop ends a pause. *)
Begin(v) ==
  /\ at[v] = "claimed" /\ ~paused /\ ~hard /\ Goto(v, "runs")
  /\ UNCHANGED <<left, saw, ran, dropped, paused, soft, hard>>

Finish(v) ==
  /\ at[v] = "runs" /\ ran' = ran + 1 /\ Goto(v, "top")
  /\ UNCHANGED <<left, saw, dropped, paused, soft, hard>>

Drop(v) ==
  /\ at[v] \in {"claimed", "runs"} /\ hard /\ dropped' = dropped + 1 /\ Goto(v, "over")
  /\ UNCHANGED <<left, saw, ran, paused, soft, hard>>

Pause == ~paused /\ paused' = TRUE /\ UNCHANGED <<left, at, saw, ran, dropped, soft, hard>>
Resume == paused /\ paused' = FALSE /\ UNCHANGED <<left, at, saw, ran, dropped, soft, hard>>
SoftStop == ~soft /\ soft' = TRUE /\ UNCHANGED <<left, at, saw, ran, dropped, paused, hard>>
(* The time for the graceful stop is over. *)
HardStop == soft /\ ~hard /\ hard' = TRUE
            /\ UNCHANGED <<left, at, saw, ran, dropped, paused, soft>>

Step(v) == Look(v) \/ Claim(v) \/ Begin(v) \/ Finish(v) \/ Drop(v)
Next == (\E v \in VUs : Step(v)) \/ Pause \/ Resume \/ SoftStop \/ HardStop
Spec == Init /\ [][Next]_vars /\ WF_vars(HardStop) /\ \A v \in VUs : SF_vars(Step(v))

Holding == Cardinality({v \in VUs : at[v] \in {"claimed", "runs"}})
Done == \A v \in VUs : at[v] = "over"

TypeOK == left \in 0..Iterations /\ ran \in Nat /\ dropped \in Nat
          /\ at \in [VUs -> {"top", "claim", "claimed", "runs", "over"}]
(* Each iteration is left, held by one VU, done or dropped, and never two of them. *)
BudgetKept == left + Holding + ran + dropped = Iterations
AllRunUnlessStopped == Done /\ ~soft => ran = Iterations
(* A test that was told to stop does so, also when it is paused. *)
StopEnds == soft ~> Done
PausesEnd == (<>[]~paused) => <>Done
=============================================================================
