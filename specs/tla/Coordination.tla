---------------------------- MODULE Coordination ----------------------------
(* One distributed run: the controller (crates/loadr-agent/src/controller.rs), its
   agents (agent.rs) and connections that break at any moment.

   What is in flight when a connection breaks is lost. A heartbeat comes every 2 s, so
   the sweeper only takes agents for lost that have no connection.

   Keep, Rejoin and OnlyFromPending are parts of the design. The configurations in
   broken/ switch off one each, and TLC has to find what goes wrong then. *)
EXTENDS Naturals, Sequences, FiniteSets, TLC

CONSTANTS
  Agents,
  MaxBreaks,       \* How many connections break, agents restart or vanish in total
  OnLoss,          \* "continue" or "abort"
  Endless,         \* The test only ends when it is told to
  Keep,            \* An agent repeats the outcome of its last run when it reconnects
  Rejoin,          \* The controller brings a reconnected agent up to date
  OnlyFromPending  \* A run that is over does not become "running" again

VARIABLES
  run,       \* The state of the run in the controller
  step,      \* Where submit() is: "no", "assign", "start" or "sent"
  todo,      \* The agents that submit() still has to write to in this step
  assigned, sent, started, stopping,
  done,      \* What the controller knows about the outcome of each agent
  lost,
  sender,    \* The connection that submit() writes to
  breaks,
  link,      \* Whether the agent has a connection
  era,       \* Which one it is
  known,     \* Whether the controller has read the registration on it
  up, down,  \* What is in flight
  has,       \* What the agent does: "none", "armed" or "running"
  told,      \* Whether it was told to stop
  queue,     \* The outcome that waits for a connection
  kept,      \* The outcome of the last run
  gone

ctl == <<run, step, todo, assigned, sent, started, stopping, done, lost, sender>>
net == <<breaks, link, era, known, up, down, gone>>
agt == <<has, told, queue, kept>>
vars == <<ctl, net, agt>>

Outcomes == {"finished", "aborted", "failed"}
Over == {"finished", "aborted", "failed"}
Terminal == run \in Over

Init ==
  /\ run = "none" /\ step = "no" /\ todo = {} /\ assigned = {} /\ sent = {}
  /\ started = FALSE /\ stopping = FALSE /\ lost = {} /\ gone = {} /\ breaks = 0
  /\ done = [a \in Agents |-> "none"]
  /\ sender = [a \in Agents |-> 0]
  /\ link = [a \in Agents |-> FALSE]
  /\ era = [a \in Agents |-> 0]
  /\ known = [a \in Agents |-> FALSE]
  /\ up = [a \in Agents |-> <<>>]
  /\ down = [a \in Agents |-> <<>>]
  /\ has = [a \in Agents |-> "none"]
  /\ told = [a \in Agents |-> FALSE]
  /\ queue = [a \in Agents |-> "none"]
  /\ kept = [a \in Agents |-> "none"]

-----------------------------------------------------------------------------
(* The controller *)

(* check_completion: the state after `d` and `l` are known. *)
Verdict(s, d, l) ==
  IF s \in Over \/ \E a \in assigned : d[a] = "none" /\ a \notin l THEN s
  ELSE IF (\E a \in assigned : d[a] = "failed") \/ (\A a \in assigned : d[a] = "none")
    THEN "failed"
  ELSE IF \E a \in assigned : d[a] = "aborted" THEN "aborted"
  ELSE "finished"

Send(a, messages) ==
  IF link[a] /\ known[a] THEN [down EXCEPT ![a] = @ \o messages] ELSE down

ToAll(message) ==
  [a \in Agents |-> IF a \in assigned /\ link[a] /\ known[a]
                    THEN Append(down[a], message) ELSE down[a]]

Submit ==
  /\ step = "no"
  /\ LET ready == {a \in Agents : link[a] /\ known[a]} IN
     /\ ready # {}
     /\ assigned' = ready /\ todo' = ready
  /\ run' = "pending" /\ step' = "assign" /\ sender' = era
  /\ UNCHANGED <<sent, started, stopping, done, lost, net, agt>>

(* With Rejoin the connection is looked up when it is needed. *)
SubmitTo(a, message) ==
  /\ a \in todo /\ todo' = todo \ {a}
  /\ down' = IF Rejoin \/ sender[a] = era[a] THEN Send(a, <<message>>) ELSE down

Assign(a) ==
  /\ step = "assign"
  /\ IF Rejoin /\ (Terminal \/ a \in lost)
       THEN a \in todo /\ todo' = todo \ {a} /\ UNCHANGED down
       ELSE SubmitTo(a, "assign")
  /\ sent' = sent \cup {a}
  /\ UNCHANGED <<run, step, assigned, started, stopping, done, lost, sender,
                 breaks, link, era, known, up, gone, agt>>

BecomesRunning == IF OnlyFromPending /\ run # "pending" THEN run ELSE "running"

AllAssigned ==
  /\ step = "assign" /\ todo = {}
  /\ step' = "start" /\ todo' = assigned /\ started' = TRUE
  /\ run' = IF Rejoin THEN BecomesRunning ELSE run
  /\ UNCHANGED <<assigned, sent, stopping, done, lost, sender, net, agt>>

Start(a) ==
  /\ step = "start" /\ SubmitTo(a, "start")
  /\ UNCHANGED <<run, step, assigned, sent, started, stopping, done, lost, sender,
                 breaks, link, era, known, up, gone, agt>>

AllStarted ==
  /\ step = "start" /\ todo = {}
  /\ step' = "sent"
  /\ run' = IF Rejoin THEN run ELSE BecomesRunning
  /\ UNCHANGED <<todo, assigned, sent, started, stopping, done, lost, sender, net, agt>>

(* stop_run or kill_run, once submit() has given out the id of the run. *)
Stop ==
  /\ step = "sent" /\ ~stopping /\ ~Terminal
  /\ stopping' = TRUE /\ down' = ToAll("stop")
  /\ UNCHANGED <<run, step, todo, assigned, sent, started, done, lost, sender,
                 breaks, link, era, known, up, gone, agt>>

(* What the loss of an agent means for the run, by policy. *)
Lose(a, channels) ==
  /\ lost' = lost \cup {a}
  /\ IF OnLoss = "continue"
       THEN run' = Verdict(run, done, lost') /\ down' = channels
       ELSE /\ run' = "failed"
            /\ down' = [b \in Agents |-> IF b \in assigned /\ b # a /\ link[b] /\ known[b]
                                         THEN Append(channels[b], "stop") ELSE channels[b]]

Sweep(a) ==
  /\ run \in {"pending", "running"} /\ ~link[a]
  /\ a \in assigned /\ a \notin lost /\ done[a] = "none"
  /\ Lose(a, down)
  /\ UNCHANGED <<step, todo, assigned, sent, started, stopping, done, sender,
                 breaks, link, era, known, up, gone, agt>>

(* register_agent *)
Register(a, resumes) ==
  LET pending == run \in {"pending", "running"} /\ a \in sent /\ done[a] = "none"
      catchUp == (IF started THEN <<"start">> ELSE <<>>)
                 \o (IF stopping \/ Terminal THEN <<"stop">> ELSE <<>>)
  IN
  /\ known' = [known EXCEPT ![a] = TRUE]
  /\ IF Rejoin /\ pending /\ ~resumes
       THEN Lose(a, down)
       ELSE /\ lost' = IF resumes THEN lost \ {a} ELSE lost
            /\ down' = IF Rejoin /\ resumes THEN [down EXCEPT ![a] = catchUp] ELSE down
            /\ UNCHANGED run
  /\ UNCHANGED <<done>>

(* handle_run_event. Only the first outcome of an agent counts. *)
Outcome(a, what) ==
  /\ done' = IF done[a] = "none" THEN [done EXCEPT ![a] = what] ELSE done
  /\ run' = Verdict(run, done', lost)
  /\ UNCHANGED <<lost, down, known>>

Receive(a) ==
  /\ link[a] /\ up[a] # <<>>
  /\ up' = [up EXCEPT ![a] = Tail(@)]
  /\ CASE Head(up[a]) = "new" -> Register(a, FALSE)
       [] Head(up[a]) = "resume" -> Register(a, TRUE)
       [] OTHER -> Outcome(a, Head(up[a]))
  /\ UNCHANGED <<step, todo, assigned, sent, started, stopping, sender,
                 breaks, link, era, gone, agt>>

-----------------------------------------------------------------------------
(* The agents *)

Connect(a) ==
  /\ ~link[a] /\ a \notin gone
  /\ link' = [link EXCEPT ![a] = TRUE]
  /\ era' = [era EXCEPT ![a] = @ + 1]
  /\ LET mine == has[a] # "none" \/ (Keep /\ kept[a] # "none") IN
     up' = [up EXCEPT ![a] = <<IF mine THEN "resume" ELSE "new">>
                             \o IF Keep /\ kept[a] # "none" /\ queue[a] = "none"
                                  THEN <<kept[a]>> ELSE <<>>]
  /\ UNCHANGED <<ctl, breaks, known, down, gone, agt>>

(* The session only goes on once the controller has answered. *)
Deliver(a) ==
  /\ link[a] /\ known[a] /\ queue[a] # "none"
  /\ up' = [up EXCEPT ![a] = Append(@, queue[a])]
  /\ queue' = [queue EXCEPT ![a] = "none"]
  /\ UNCHANGED <<ctl, breaks, link, era, known, down, gone, has, told, kept>>

Ends(a, what) ==
  /\ has' = [has EXCEPT ![a] = "none"]
  /\ queue' = [queue EXCEPT ![a] = what]
  /\ kept' = [kept EXCEPT ![a] = what]

Handle(a) ==
  /\ link[a] /\ down[a] # <<>>
  /\ down' = [down EXCEPT ![a] = Tail(@)]
  /\ CASE Head(down[a]) = "assign" ->
            \/ has[a] = "none" /\ has' = [has EXCEPT ![a] = "armed"]
               /\ UNCHANGED <<told, queue, kept>>
            \/ has[a] = "none" /\ Ends(a, "failed") /\ UNCHANGED told
            \/ has[a] # "none" /\ UNCHANGED agt
       [] Head(down[a]) = "start" ->
            /\ has' = [has EXCEPT ![a] = IF @ = "armed" THEN "running" ELSE @]
            /\ UNCHANGED <<told, queue, kept>>
       [] Head(down[a]) = "stop" ->
            /\ told' = [told EXCEPT ![a] = @ \/ has[a] # "none"]
            /\ UNCHANGED <<has, queue, kept>>
  /\ UNCHANGED <<ctl, breaks, link, era, known, up, gone>>

(* The end that the test comes to by itself, *)
EndsItself(a) ==
  /\ has[a] = "running" /\ ~Endless
  /\ \E what \in Outcomes : Ends(a, what)
  /\ UNCHANGED <<ctl, net, told>>

(* and the one after a stop. *)
EndsAsTold(a) ==
  /\ has[a] = "running" /\ told[a]
  /\ Ends(a, "aborted")
  /\ UNCHANGED <<ctl, net, told>>

-----------------------------------------------------------------------------
(* What goes wrong *)

Cut(a) ==
  /\ breaks < MaxBreaks /\ breaks' = breaks + 1
  /\ link' = [link EXCEPT ![a] = FALSE]
  /\ known' = [known EXCEPT ![a] = FALSE]
  /\ up' = [up EXCEPT ![a] = <<>>]
  /\ down' = [down EXCEPT ![a] = <<>>]

Break(a) == link[a] /\ Cut(a) /\ UNCHANGED <<ctl, era, gone, agt>>

Forget(a) ==
  /\ has' = [has EXCEPT ![a] = "none"]
  /\ told' = [told EXCEPT ![a] = FALSE]
  /\ queue' = [queue EXCEPT ![a] = "none"]
  /\ kept' = [kept EXCEPT ![a] = "none"]

(* The process dies, and a new one comes with the same id. *)
Restart(a) == a \notin gone /\ Cut(a) /\ Forget(a) /\ UNCHANGED <<ctl, era, gone>>

(* It dies for good. *)
Vanish(a) ==
  /\ a \notin gone /\ Cut(a) /\ Forget(a) /\ gone' = gone \cup {a}
  /\ UNCHANGED <<ctl, era>>

-----------------------------------------------------------------------------
Works(a) ==
  \/ Assign(a) \/ Start(a) \/ Sweep(a) \/ Receive(a) \/ Connect(a)
  \/ Deliver(a) \/ Handle(a) \/ EndsItself(a) \/ EndsAsTold(a)

Next ==
  \/ Submit \/ AllAssigned \/ AllStarted \/ Stop
  \/ \E a \in Agents : Works(a) \/ Break(a) \/ Restart(a) \/ Vanish(a)

Fair ==
  /\ WF_vars(AllAssigned) /\ WF_vars(AllStarted)
  /\ \A a \in Agents :
       /\ WF_vars(Assign(a)) /\ WF_vars(Start(a)) /\ WF_vars(Sweep(a))
       /\ WF_vars(Receive(a)) /\ WF_vars(Connect(a)) /\ WF_vars(Deliver(a))
       /\ WF_vars(Handle(a)) /\ WF_vars(EndsItself(a)) /\ WF_vars(EndsAsTold(a))

Spec == Init /\ [][Next]_vars /\ Fair

-----------------------------------------------------------------------------
TypeOK ==
  /\ run \in {"none", "pending", "running"} \cup Over
  /\ step \in {"no", "assign", "start", "sent"}
  /\ todo \subseteq assigned /\ sent \subseteq assigned /\ lost \subseteq assigned
  /\ assigned \subseteq Agents /\ gone \subseteq Agents
  /\ done \in [Agents -> {"none"} \cup Outcomes]
  /\ has \in [Agents -> {"none", "armed", "running"}]
  /\ queue \in [Agents -> {"none"} \cup Outcomes]
  /\ kept \in [Agents -> {"none"} \cup Outcomes]
  /\ breaks \in 0..MaxBreaks

(* No agent works on a run that nobody has given it. *)
OnlyAssignedWork == \A a \in Agents : has[a] # "none" => a \in assigned

(* A run only passes if each agent has finished, or is lost and that is accepted. *)
PassIsEarned ==
  [][run # "finished" /\ run' = "finished" =>
       /\ \E a \in assigned : done'[a] = "finished"
       /\ \A a \in assigned : done'[a] = "finished" \/ (done'[a] = "none" /\ a \in lost')
       /\ OnLoss = "abort" => \A a \in assigned : done'[a] = "finished"]_vars

(* The result of a run never changes. *)
ResultStays == [][Terminal => run' = run]_vars

(* An outcome that is known is not replaced. *)
OutcomeStays == [][\A a \in Agents : done[a] # "none" => done'[a] = done[a]]_vars

(* An agent that is there is only taken for lost if it knows nothing of the run. *)
WorkCounts == [][\A a \in lost' \ lost : link[a] => kept[a] = "none" /\ has[a] = "none"]_vars

(* Each run comes to an end. *)
RunsEnd == run = "pending" ~> Terminal

Free == \A a \in Agents : has[a] = "none"

(* An agent does not stay busy with a run that is over or was stopped. *)
AgentsGetFree == (stopping \/ Terminal) ~> Free
=============================================================================
