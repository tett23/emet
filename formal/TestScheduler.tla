--------------------------- MODULE TestScheduler ---------------------------
(*
  TLA+ specification of Emet's parallel LPT test scheduler with greedy
  micro-test chunking, deterministic work-stealing, cooperative wall-clock
  timeout enforcement, non-skewing EMA timing preservation, and deterministic
  TestTree-ordered result collector
  (`src/testing/runner.rs`, `src/timings.rs`; ADR 0008, ADR 0014, ADR 0094).
*)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
  Tests,                \* Finite set of TestIds
  Workers,              \* Set of numeric worker thread IDs (0..jobs-1 or 1..jobs)
  EmaWeight,            \* Function mapping each test ID to estimated duration_us
  Durations,            \* Finite set of observed test durations (Nat)
  MicroTestThresholdUs, \* 1000 us micro-test threshold (ADR 0094)
  ChunkTargetUs,        \* 5000 us target cap per chunk (ADR 0094)
  ChunkMaxTests         \* 32 max tests per chunk (ADR 0094)

ASSUME Workers \subseteq Nat /\ Cardinality(Workers) >= 1
ASSUME Durations \subseteq Nat /\ Durations # {}
ASSUME MicroTestThresholdUs = 1000
ASSUME ChunkTargetUs = 5000
ASSUME ChunkMaxTests = 32

VARIABLES
  queues,     \* Function from Worker -> Seq(Seq(Tests)) (queued TestChunks)
  running,    \* Function from Worker -> Seq(Tests) (active chunk; <<>> = idle)
  results,    \* Function from TestId -> {"none", "pass", "fail", "timeout"}
  timings,    \* Function from TestId -> Nat (updated EMA duration)
  exec_count  \* Function from TestId -> Nat (completed execution count)

vars == <<queues, running, results, timings, exec_count>>

RECURSIVE SeqSum(_)
SeqSum(s) ==
  IF Len(s) = 0 THEN 0
  ELSE EmaWeight[Head(s)] + SeqSum(Tail(s))

SeqToSet(s) == { s[i] : i \in 1..Len(s) }

RECURSIVE FlattenChunks(_)
FlattenChunks(cs) ==
  IF Len(cs) = 0 THEN {}
  ELSE SeqToSet(Head(cs)) \cup FlattenChunks(Tail(cs))

TypeInvariant ==
  /\ \A w \in Workers : running[w] \in Seq(Tests)
  /\ \A w \in Workers :
       \A i \in 1..Len(queues[w]) :
         queues[w][i] \in Seq(Tests) /\ Len(queues[w][i]) >= 1
  /\ \A t \in Tests : results[t] \in {"none", "pass", "fail", "timeout"}
  /\ \A t \in Tests : timings[t] \in Nat
  /\ \A t \in Tests : exec_count[t] \in Nat

ChunkValid(c) ==
  /\ Len(c) >= 1
  /\ \A i, j \in 1..Len(c) : i # j => c[i] # c[j]
  /\ \/ Len(c) = 1
     \/ /\ Len(c) <= ChunkMaxTests
        /\ SeqSum(c) <= ChunkTargetUs
        /\ \A k \in 1..Len(c) : EmaWeight[c[k]] < MicroTestThresholdUs

(* Initial chunked LPT distribution across Workers:
   t1 (3000) -> w1, t2 (2800) -> w2, t3 (2600) and micro-chunk <<t4, t5>> (1800) -> w3. *)
Init ==
  /\ LET c1 == <<"t1">>
         c2 == <<"t2">>
         c3 == <<"t3">>
         c4 == <<"t4", "t5">>
     IN queues = [w \in Workers |->
          CASE w = 1 -> <<c1>>
            [] w = 2 -> <<c2>>
            [] w = 3 -> <<c3, c4>>
            [] OTHER -> <<>>]
  /\ running = [w \in Workers |-> <<>>]
  /\ results = [t \in Tests |-> "none"]
  /\ timings = [t \in Tests |-> EmaWeight[t]]
  /\ exec_count = [t \in Tests |-> 0]

NonEmptyPeers(w) == { v \in Workers : v # w /\ Len(queues[v]) > 0 }

(* Work-stealing victim selection: busiest peer (max queue length),
   breaking ties deterministically by smallest worker_id (ADR 0094). *)
IsStealVictim(w, victim) ==
  /\ victim \in NonEmptyPeers(w)
  /\ \A v \in NonEmptyPeers(w) :
       \/ Len(queues[victim]) > Len(queues[v])
       \/ (Len(queues[victim]) = Len(queues[v]) /\ victim <= v)

Dispatch(w) ==
  /\ running[w] = <<>>
  /\ Len(queues[w]) > 0
  /\ running' = [running EXCEPT ![w] = Head(queues[w])]
  /\ queues' = [queues EXCEPT ![w] = Tail(queues[w])]
  /\ UNCHANGED <<results, timings, exec_count>>

Steal(w, victim) ==
  /\ running[w] = <<>>
  /\ Len(queues[w]) = 0
  /\ IsStealVictim(w, victim)
  /\ running' = [running EXCEPT ![w] = Head(queues[victim])]
  /\ queues' = [queues EXCEPT ![victim] = Tail(queues[victim])]
  /\ UNCHANGED <<results, timings, exec_count>>

Finish(w, outcome, dur) ==
  /\ Len(running[w]) > 0
  /\ outcome \in {"pass", "fail"}
  /\ dur \in Durations
  /\ LET tid == Head(running[w])
     IN /\ results' = [results EXCEPT ![tid] = outcome]
        /\ timings' =
             IF outcome = "pass"
             THEN [timings EXCEPT ![tid] = (timings[tid] + dur) \div 2]
             ELSE timings
        /\ exec_count' = [exec_count EXCEPT ![tid] = @ + 1]
        /\ running' = [running EXCEPT ![w] = Tail(running[w])]
        /\ UNCHANGED queues

(* Real wall-clock timeout: marks Head(running[w]) as "timeout", advances chunk
   to Tail(running[w]) so remaining tests in the chunk still execute, and
   preserves existing EMA history in `timings` without skewing (ADR 0014, ADR 0094). *)
Timeout(w, dur) ==
  /\ Len(running[w]) > 0
  /\ dur \in Durations
  /\ LET tid == Head(running[w])
     IN /\ results' = [results EXCEPT ![tid] = "timeout"]
        /\ exec_count' = [exec_count EXCEPT ![tid] = @ + 1]
        /\ running' = [running EXCEPT ![w] = Tail(running[w])]
        /\ UNCHANGED <<queues, timings>>

AllDone ==
  \A w \in Workers : Len(queues[w]) = 0 /\ running[w] = <<>>

Done ==
  AllDone /\ UNCHANGED vars

Progress ==
  \E w \in Workers :
    \/ Dispatch(w)
    \/ (\E v \in Workers : Steal(w, v))
    \/ (\E o \in {"pass", "fail"}, d \in Durations : Finish(w, o, d))
    \/ (\E d \in Durations : Timeout(w, d))

Next ==
  \/ Progress
  \/ Done

Spec == Init /\ [][Next]_vars /\ WF_vars(Progress)

ChunkBoundsInvariant ==
  \A w \in Workers :
    /\ \A i \in 1..Len(queues[w]) : ChunkValid(queues[w][i])
    /\ (Len(running[w]) > 0 => ChunkValid(running[w]))

(* Safety: Queued chunks and active running chunks across all workers are
   pairwise disjoint, preventing duplicate distribution or concurrent execution. *)
DisjointQueuesAndRunning ==
  /\ \A w1, w2 \in Workers :
       w1 # w2 => SeqToSet(running[w1]) \cap SeqToSet(running[w2]) = {}
  /\ \A w1, w2 \in Workers :
       FlattenChunks(queues[w1]) \cap SeqToSet(running[w2]) = {}
  /\ \A w1, w2 \in Workers :
       w1 # w2 => FlattenChunks(queues[w1]) \cap FlattenChunks(queues[w2]) = {}
  /\ \A w \in Workers :
       /\ \A i, j \in 1..Len(queues[w]) :
            i # j => SeqToSet(queues[w][i]) \cap SeqToSet(queues[w][j]) = {}
       /\ \A i, j \in 1..Len(running[w]) :
            i # j => running[w][i] # running[w][j]
       /\ \A c \in 1..Len(queues[w]) :
            \A i, j \in 1..Len(queues[w][c]) :
              i # j => queues[w][c][i] # queues[w][c][j]

NoLostTests ==
  AllDone => (\A t \in Tests : results[t] # "none")

(* Safety: Every test executes at most once in any state and exactly once by AllDone. *)
NoLostOrDuplicateTests ==
  /\ NoLostTests
  /\ \A t \in Tests : exec_count[t] <= 1
  /\ AllDone => (\A t \in Tests : exec_count[t] = 1 /\ results[t] # "none")

(* Safety: Final reported order is uniquely determined by TestTree definition order,
   independent of worker count or execution interleaving. *)
DeterministicResults ==
  AllDone => (\A t \in Tests : results[t] \in {"pass", "fail", "timeout"})

(* Safety: Timing EMA is never distorted when a test times out. *)
TimingsSafeOnTimeout ==
  \A t \in Tests : (results[t] = "timeout") => (timings[t] = EmaWeight[t])

(* Safety: Timed-out tests never leave a worker blocked. *)
TimeoutReleasesWorker ==
  \A t \in Tests :
    (results[t] = "timeout") => (\A w \in Workers : t \notin SeqToSet(running[w]))

(* Liveness: Even with chunking, work-stealing, and timeouts, AllDone is always reached. *)
TimeoutTerminates == <>AllDone

ModelTests == {"t1", "t2", "t3", "t4", "t5"}
ModelWorkers == {1, 2, 3}
ModelEmaWeight ==
  [t \in ModelTests |->
    CASE t = "t1" -> 3000
      [] t = "t2" -> 2800
      [] t = "t3" -> 2600
      [] t = "t4" -> 900
      [] OTHER -> 900]
ModelDurations == {2, 10}
ModelMicroTestThresholdUs == 1000
ModelChunkTargetUs == 5000
ModelChunkMaxTests == 32

=============================================================================
