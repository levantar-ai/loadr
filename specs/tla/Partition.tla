----------------------------- MODULE Partition ------------------------------
(* How a test is divided between agents (Partition in crates/loadr-core/src/executor.rs)
   and a new number of VUs between those that are left (scale_shares in
   crates/loadr-agent/src/controller.rs). Nothing here moves: the assumptions are
   checked for every size up to the bounds. *)
EXTENDS Integers, Sequences, FiniteSets

CONSTANTS MaxParts, MaxThings,
          Remainder  \* FALSE leaves out what does not divide, which has to be noticed

Min(a, b) == IF a < b THEN a ELSE b
Max(a, b) == IF a > b THEN a ELSE b
Clamp(n, low, high) == Max(low, Min(n, high))

RECURSIVE Sum(_, _)
Sum(f, n) == IF n = 0 THEN 0 ELSE f[n] + Sum(f, n - 1)

(* A part is [from, to) of `of` equal shares. *)
Share(from, to, of, n) ==
  (to - from) * (n \div of) + (IF Remainder THEN Clamp(n % of, from, to) - from ELSE 0)

InTest(from, to, of, n) ==
  LET width == to - from IN (n \div width) * of + from + (n % width)

ScaleShare(total, agents, i) == (total \div agents) + (IF i < (total % agents) THEN 1 ELSE 0)

Equal(of, n) == [i \in 1..of |-> Share(i - 1, i, of, n)]
Mine(from, to, of, n) == {InTest(from, to, of, k) : k \in 0..(Share(from, to, of, n) - 1)}

Sizes == (1..MaxParts) \X (0..MaxThings)

(* The agents together do exactly what was asked for, *)
ASSUME NothingLostOrDoubled == \A s \in Sizes : Sum(Equal(s[1], s[2]), s[1]) = s[2]

(* and no agent has more than one thing more than another. *)
ASSUME Fair == \A s \in Sizes : \A i, j \in 1..s[1] :
                 Equal(s[1], s[2])[i] - Equal(s[1], s[2])[j] \in -1..1

(* Parts of different sizes add up as well, wherever the cuts are. *)
ASSUME AnyCutAddsUp ==
  \A s \in Sizes : \A cut \in 1..(s[1] - 1) :
    Share(0, cut, s[1], s[2]) + Share(cut, s[1], s[1], s[2]) = s[2]

(* The numbers that VUs and iterations get in the whole test: each one once, from 0. *)
ASSUME NumbersAreUnique ==
  \A s \in Sizes : \A cut \in 1..(s[1] - 1) :
    LET left == Mine(0, cut, s[1], s[2])
        right == Mine(cut, s[1], s[1], s[2])
    IN left \cap right = {} /\ left \cup right = 0..(s[2] - 1)

(* A change of the number of VUs gives what the start with that number gives. *)
ASSUME ScaleAgrees ==
  \A s \in Sizes : \A i \in 1..s[1] :
    ScaleShare(s[2], s[1], i - 1) = Share(i - 1, i, s[1], s[2])

VARIABLE nothing
Spec == nothing = 0 /\ [][FALSE]_nothing
=============================================================================
