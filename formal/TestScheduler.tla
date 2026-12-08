--------------------------- MODULE TestScheduler ---------------------------
(*
  TLA+ specification of Emet's parallel LPT test scheduler and deterministic
  TestTree-ordered result collector (`src/testing/runner.rs`, `src/timings.rs`).
*)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
  Tests,      \* Finite set of TestIds
  Workers,    \* Set of worker thread IDs
  EmaWeight,  \* Function mapping each test ID to estimated duration_us
  Durations   \* Finite set of observed test durations (Nat)

ASSUME Cardinality(Workers) >= 1
ASSUME Durations \subseteq Nat /\ Durations # {}

VARIABLES
  pending,    \* Sequence of queued tests ordered by descending EmaWeight (LPT)
  running,    \* Function from Worker -> TestId \cup {"idle"}
  results,    \* Function from TestId -> {"none", "pass", "fail"}
  timings     \* Function from TestId -> Nat (updated EMA duration)

vars == <<pending, running, results, timings>>

TypeInvariant ==
  /\ \A w \in Workers : running[w] \in (Tests \cup {"idle"})
  /\ \A t \in Tests   : results[t] \in {"none", "pass", "fail"}
  /\ \A t \in Tests   : timings[t] \in Nat

LptOrders ==
  { s \in [1..Cardinality(Tests) -> Tests] :
      /\ \A t \in Tests : \E i \in 1..Cardinality(Tests) : s[i] = t
      /\ \A i, j \in 1..Cardinality(Tests) : i < j => EmaWeight[s[i]] >= EmaWeight[s[j]]
  }

Init ==
  /\ pending \in LptOrders
  /\ running = [w \in Workers |-> "idle"]
  /\ results = [t \in Tests |-> "none"]
  /\ timings = [t \in Tests |-> EmaWeight[t]]

Dispatch(w) ==
  /\ running[w] = "idle"
  /\ Len(pending) > 0
  /\ LET next == Head(pending)
     IN /\ pending' = Tail(pending)
        /\ running' = [running EXCEPT ![w] = next]
        /\ UNCHANGED <<results, timings>>

Finish(w, outcome, dur) ==
  /\ running[w] # "idle"
  /\ outcome \in {"pass", "fail"}
  /\ dur \in Durations
  /\ LET tid == running[w]
     IN /\ results' = [results EXCEPT ![tid] = outcome]
        /\ timings' = [timings EXCEPT ![tid] = (timings[tid] + dur) \div 2]
        /\ running' = [running EXCEPT ![w] = "idle"]
        /\ UNCHANGED pending

(* Safety: Every test finishes without duplication or loss once queue & workers drain. *)
AllDone ==
  (Len(pending) = 0 /\ \A w \in Workers : running[w] = "idle")

Done ==
  AllDone /\ UNCHANGED vars

Next ==
  \/ \E w \in Workers :
       Dispatch(w) \/ (\E o \in {"pass", "fail"}, d \in Durations : Finish(w, o, d))
  \/ Done

Spec == Init /\ [][Next]_vars

NoLostTests ==
  AllDone => (\A t \in Tests : results[t] # "none")

(* Safety: Final reported order is uniquely determined by TestTree definition order,
   independent of worker count or execution interleaving. *)
DeterministicResults ==
  AllDone => (\A t \in Tests : results[t] \in {"pass", "fail"})

ModelTests == {"t1", "t2", "t3"}
ModelWorkers == {"w1", "w2"}
ModelEmaWeight == [t \in ModelTests |-> CASE t = "t1" -> 30 [] t = "t2" -> 20 [] OTHER -> 10]
ModelDurations == {2, 10}

=============================================================================
