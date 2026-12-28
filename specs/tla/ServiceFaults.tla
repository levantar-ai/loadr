--------------------------- MODULE ServiceFaults ----------------------------
(* Faults in front of a Kubernetes service (crates/loadr-kube/src/chaos.rs): a copy of
   the service keeps the pods reachable, a proxy pod goes in between, and the service
   selects the proxy instead. Each request to the cluster is one step, loadr may die
   between any two of them, and two of them may be at work on the same service. *)
EXTENDS Naturals, FiniteSets

CONSTANTS Runs, MaxDeaths,
          CopyFirst,   \* The copy is made before anything else, and only one can make it
          NoteAtOnce   \* The service remembers its selector in the same request

VARIABLES
  selects,  \* What the service sends its traffic to: "pods" or "proxy"
  note,     \* Whether the service knows its own selector (the annotation)
  copy, proxy,  \* Who made them; "no" if they are not there
  at, deaths, cleaning
vars == <<selects, note, copy, proxy, at, deaths, cleaning>>

Init ==
  /\ selects = "pods" /\ note = FALSE /\ copy = "no" /\ proxy = "no"
  /\ at = [r \in Runs |-> "new"] /\ deaths = 0 /\ cleaning = "no"

Goto(r, place) == at' = [at EXCEPT ![r] = place]
Same == UNCHANGED <<deaths, cleaning>>

(* selector_of *)
Look(r) ==
  /\ at[r] = "new"
  /\ Goto(r, IF note THEN "refused" ELSE "copy")
  /\ UNCHANGED <<selects, note, copy, proxy>> /\ Same

MakeCopy(r) ==
  /\ at[r] = "copy"
  /\ IF CopyFirst /\ copy # "no" THEN Goto(r, "refused") /\ UNCHANGED copy
     ELSE Goto(r, "proxy") /\ copy' = r
  /\ UNCHANGED <<selects, note, proxy>> /\ Same

MakeProxy(r) ==
  /\ at[r] = "proxy"
  /\ \/ proxy = "no" /\ proxy' = r /\ Goto(r, "switch")
     \/ UNCHANGED proxy /\ Goto(r, "undo proxy")    \* Refused, or it does not start
  /\ UNCHANGED <<selects, note, copy>> /\ Same

Switch(r) ==
  /\ at[r] = "switch"
  /\ \/ /\ ~note /\ selects' = "proxy" /\ note' = NoteAtOnce
        /\ Goto(r, IF NoteAtOnce THEN "active" ELSE "note")
     \/ Goto(r, "undo proxy") /\ UNCHANGED <<selects, note>>
  /\ UNCHANGED <<copy, proxy>> /\ Same

Note(r) ==
  /\ at[r] = "note" /\ note' = TRUE /\ Goto(r, "active")
  /\ UNCHANGED <<selects, copy, proxy>> /\ Same

(* revert: the selector first, then the proxy, then the copy. *)
Restore(r) ==
  /\ at[r] = "active" /\ Goto(r, "undo proxy")
  /\ IF note THEN selects' = "pods" /\ note' = FALSE ELSE UNCHANGED <<selects, note>>
  /\ UNCHANGED <<copy, proxy>> /\ Same

DropProxy(r) ==
  /\ at[r] = "undo proxy" /\ proxy' = "no" /\ Goto(r, "undo copy")
  /\ UNCHANGED <<selects, note, copy>> /\ Same

DropCopy(r) ==
  /\ at[r] = "undo copy" /\ copy' = "no" /\ Goto(r, "over")
  /\ UNCHANGED <<selects, note, proxy>> /\ Same

Die(r) ==
  /\ deaths < MaxDeaths /\ deaths' = deaths + 1
  /\ at[r] \notin {"new", "refused", "over", "dead"} /\ Goto(r, "dead")
  /\ UNCHANGED <<selects, note, copy, proxy, cleaning>>

(* `loadr chaos clean`, once nobody is at work: the traces it goes by are the note and
   the copy. *)
Quiet == \A r \in Runs : at[r] \in {"refused", "over", "dead"}

Clean ==
  /\ Quiet
  /\ \/ cleaning = "no" /\ (note \/ copy # "no") /\ cleaning' = "restore"
        /\ UNCHANGED <<selects, note, copy, proxy>>
     \/ cleaning = "restore" /\ cleaning' = "proxy" /\ UNCHANGED <<copy, proxy>>
        /\ IF note THEN selects' = "pods" /\ note' = FALSE ELSE UNCHANGED <<selects, note>>
     \/ cleaning = "proxy" /\ proxy' = "no" /\ cleaning' = "copy"
        /\ UNCHANGED <<selects, note, copy>>
     \/ cleaning = "copy" /\ copy' = "no" /\ cleaning' = "no"
        /\ UNCHANGED <<selects, note, proxy>>
  /\ UNCHANGED <<at, deaths>>

Step(r) == Look(r) \/ MakeCopy(r) \/ MakeProxy(r) \/ Switch(r) \/ Note(r)
           \/ Restore(r) \/ DropProxy(r) \/ DropCopy(r)
Next == Clean \/ \E r \in Runs : Step(r) \/ Die(r)
Spec == Init /\ [][Next]_vars /\ WF_vars(Clean) /\ \A r \in Runs : WF_vars(Step(r))

AsBefore == selects = "pods" /\ ~note /\ copy = "no" /\ proxy = "no"

(* Traffic is never sent to something that is not there. *)
ServiceWorks == selects = "proxy" => proxy # "no" /\ copy # "no"
(* The way back is known at any time. *)
WayBackKnown == selects = "proxy" => note
(* Without a crash nothing is left, and nobody has to clean. *)
LeavesNothing == Quiet /\ deaths = 0 => AsBefore
(* `clean` finds all that a crash can leave. *)
CleanFindsAll == Quiet /\ cleaning = "no" /\ ~note /\ copy = "no" => AsBefore
(* Two at the same time do not undo each other's faults. *)
OwnOnly == [][\A r \in Runs : at[r] = "active" /\ at'[r] = "active" => selects' = selects]_vars
AllUndone == <>[]AsBefore
=============================================================================
