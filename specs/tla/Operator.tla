------------------------------ MODULE Operator ------------------------------
(* The Kubernetes operator (crates/loadr-kube/src/operator.rs) takes one LoadTest to its
   result. It may die between any two requests, also between a result and the note of it,
   and for a moment the old and the new one may both be at work. *)
EXTENDS Naturals, FiniteSets

CONSTANTS Operators, MaxDeaths,
          TestLast  \* The test's own job is created after all that it needs

VARIABLES phase,          \* What the status says
          agents, test,   \* The jobs: "no", "runs", "passed", "failed"
          created,        \* How often the test was started
          alone,          \* Whether the test ever ran without its agents
          at, saw,        \* Of each operator: what it does, and the phase it goes by
          deaths
vars == <<phase, agents, test, created, alone, at, saw, deaths>>

Final == {"Passed", "Failed", "Error"}
Init == /\ phase = "" /\ agents = "no" /\ test = "no" /\ created = 0 /\ alone = FALSE
        /\ at = [o \in Operators |-> "idle"] /\ saw = [o \in Operators |-> ""]
        /\ deaths = 0

Goto(o, place) == at' = [at EXCEPT ![o] = place]

Look(o) ==
  /\ at[o] = "idle" /\ phase \notin Final
  /\ saw' = [saw EXCEPT ![o] = phase] /\ Goto(o, "find")
  /\ UNCHANGED <<phase, agents, test, created, alone, deaths>>

Find(o) ==
  /\ at[o] = "find"
  /\ Goto(o, CASE test = "no" /\ saw[o] \notin {"", "Pending"} -> "error"
               [] test = "no" -> IF TestLast THEN "agents" ELSE "test"
               [] test = "runs" -> "note"
               [] OTHER -> "tidy")
  /\ UNCHANGED <<phase, agents, test, created, alone, saw, deaths>>

(* `ensure`: what is there already stays as it is. *)
MakeAgents(o) ==
  /\ at[o] = "agents" /\ agents' = IF agents = "no" THEN "runs" ELSE agents
  /\ Goto(o, IF TestLast THEN "test" ELSE "note")
  /\ UNCHANGED <<phase, test, created, alone, saw, deaths>>

MakeTest(o) ==
  /\ at[o] = "test"
  /\ IF test = "no" THEN test' = "runs" /\ created' = created + 1 /\ alone' = (agents = "no")
                    ELSE UNCHANGED <<test, created, alone>>
  /\ Goto(o, IF TestLast THEN "note" ELSE "agents")
  /\ UNCHANGED <<phase, agents, saw, deaths>>

Refused(o) ==  \* Such as by a quota
  /\ at[o] \in {"agents", "test"} /\ deaths < MaxDeaths /\ deaths' = deaths + 1
  /\ phase' = "Pending" /\ Goto(o, "idle")
  /\ UNCHANGED <<agents, test, created, alone, saw>>

NoteRunning(o) ==
  /\ at[o] = "note" /\ phase' = "Running" /\ Goto(o, "idle")
  /\ UNCHANGED <<agents, test, created, alone, saw, deaths>>

NoteError(o) ==
  /\ at[o] = "error" /\ phase' = "Error" /\ Goto(o, "idle")
  /\ UNCHANGED <<agents, test, created, alone, saw, deaths>>

Tidy(o) ==
  /\ at[o] = "tidy" /\ agents' = "no" /\ Goto(o, "result")
  /\ UNCHANGED <<phase, test, created, alone, saw, deaths>>

NoteResult(o) ==
  /\ at[o] = "result" /\ phase' = IF test = "passed" THEN "Passed" ELSE "Failed"
  /\ Goto(o, "idle")
  /\ UNCHANGED <<agents, test, created, alone, saw, deaths>>

TestEnds ==
  /\ test = "runs" /\ agents = "runs" /\ test' \in {"passed", "failed"}
  /\ UNCHANGED <<phase, agents, created, alone, at, saw, deaths>>

Die(o) ==
  /\ at[o] # "idle" /\ deaths < MaxDeaths /\ deaths' = deaths + 1 /\ Goto(o, "idle")
  /\ UNCHANGED <<phase, agents, test, created, alone, saw>>

Step(o) == \/ Look(o) \/ Find(o) \/ MakeAgents(o) \/ MakeTest(o) \/ NoteRunning(o)
           \/ NoteError(o) \/ Tidy(o) \/ NoteResult(o)
Next == TestEnds \/ \E o \in Operators : Step(o) \/ Refused(o) \/ Die(o)
Spec == Init /\ [][Next]_vars /\ WF_vars(TestEnds) /\ \A o \in Operators : WF_vars(Step(o))

RunsOnce == created <= 1
NeverAlone == ~alone
ResultRight == /\ phase = "Passed" => test = "passed"
               /\ phase = "Failed" => test = "failed"
               /\ phase # "Error"
GetsResult == <>[](phase \in Final)
AgentsRemoved == <>[](agents = "no")
=============================================================================
