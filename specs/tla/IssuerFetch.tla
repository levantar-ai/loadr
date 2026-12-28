---------------------------- MODULE IssuerFetch -----------------------------
(* Connections that fail because the server does not send the certificate of its issuer
   (found_issuers in crates/loadr-protocols/src/certs.rs). One of them fetches it, and
   each of them has to try again once it is there. *)
EXTENDS Naturals

CONSTANTS Users,
          LockFirst  \* The list of what is wanted is only read by who has the lock

VARIABLES at, knew, mine, wanted, lock, known, fetches
vars == <<at, knew, mine, wanted, lock, known, fetches>>

Init == /\ at = [u \in Users |-> "new"] /\ knew = [u \in Users |-> FALSE]
        /\ mine = [u \in Users |-> FALSE] /\ wanted = FALSE /\ lock = "free"
        /\ known = FALSE /\ fetches = 0

Goto(u, place) == at' = [at EXCEPT ![u] = place]

Connect(u) ==
  /\ at[u] = "new" /\ knew' = [knew EXCEPT ![u] = known] /\ Goto(u, "handshake")
  /\ UNCHANGED <<mine, wanted, lock, known, fetches>>

Handshake(u) ==
  /\ at[u] = "handshake"
  /\ IF known THEN Goto(u, "fine") /\ UNCHANGED wanted
              ELSE wanted' = TRUE /\ Goto(u, IF LockFirst THEN "lock" ELSE "take")
  /\ UNCHANGED <<knew, mine, lock, known, fetches>>

Take(u) ==
  /\ at[u] = "take" /\ mine' = [mine EXCEPT ![u] = wanted] /\ wanted' = FALSE
  /\ Goto(u, IF LockFirst THEN "fetch" ELSE IF wanted THEN "lock" ELSE "look")
  /\ UNCHANGED <<knew, lock, known, fetches>>

Lock(u) ==
  /\ at[u] = "lock" /\ lock = "free" /\ lock' = u
  /\ Goto(u, IF LockFirst THEN "take" ELSE "fetch")
  /\ UNCHANGED <<knew, mine, wanted, known, fetches>>

(* What was tried a moment ago is not tried again. *)
Fetch(u) ==
  /\ at[u] = "fetch" /\ lock' = "free" /\ Goto(u, "look")
  /\ IF mine[u] /\ fetches = 0 THEN fetches' = 1 /\ known' = TRUE ELSE UNCHANGED <<fetches, known>>
  /\ UNCHANGED <<knew, mine, wanted>>

Look(u) ==
  /\ at[u] = "look" /\ Goto(u, IF known /\ ~knew[u] THEN "fine" ELSE "failed")
  /\ UNCHANGED <<knew, mine, wanted, lock, known, fetches>>

Step(u) == Connect(u) \/ Handshake(u) \/ Take(u) \/ Lock(u) \/ Fetch(u) \/ Look(u)
Next == \E u \in Users : Step(u)
Spec == Init /\ [][Next]_vars /\ \A u \in Users : SF_vars(Step(u))

NobodyFails == \A u \in Users : at[u] # "failed"
FetchedOnce == fetches <= 1
AllConnect == <>(\A u \in Users : at[u] = "fine")
=============================================================================
