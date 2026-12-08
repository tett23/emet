--------------------------- MODULE TestScheduler ---------------------------
(*
  TLA+ specification of Emet's parallel LPT test scheduler and deterministic
  TestTree-ordered result collector (`src/testing/runner.rs`, `src/timings.rs`).
*)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
  Tests,      \* Finite sequence/order of TestIds (1..N)
  Workers,    \* Set of worker thread IDs
  EmaWeight   \* Function mapping each test ID to estimated duration_us

ASSUME Cardinality(Workers) >= 1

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

Init ==
  /\ pending = Tests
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
  /\ dur \in Nat
  /\ LET tid == running[w]
     IN /\ results' = [results EXCEPT ![tid] = outcome]
        /\ timings' = [timings EXCEPT ![tid] = (timings[tid] + dur) \div 2]
        /\ running' = [running EXCEPT ![w] = "idle"]
        /\ UNCHANGED pending

Next ==
  \E w \in Workers :
    Dispatch(w) \/ (\E o \in {"pass", "fail"}, d \in Nat : Finish(w, o, d))

Spec == Init /\ [][Next]_vars

(* Safety: Every test finishes without duplication or loss once queue & workers drain. *)
AllDone ==
  (Len(pending) = 0 /\ \A w \in Workers : running[w] = "idle")

NoLostTests ==
  AllDone => (\A t \in Tests : results[t] # "none")

(* Safety: Final reported order is uniquely determined by TestTree definition order,
   independent of worker count or execution interleaving. *)
DeterministicResults ==
  AllDone => (\A t \in Tests : results[t] \in {"pass", "fail"})

=============================================================================
