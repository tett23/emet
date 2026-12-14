--------------------------- MODULE WhereThunkThreads ---------------------------
(***************************************************************************)
(* Memo cells of `where` thunks and `lazy` expressions shared by several  *)
(* evaluator threads (Emet ADR 0081).  Each thread has its own stack of   *)
(* frames and its own captured continuations; a captured continuation is  *)
(* resumed only by the thread that captured it.  A cell is Pending, Busy  *)
(* or Done; a Busy cell records the thread that claimed it.  A Force     *)
(* frame writes the result of its cell and keeps the cell's guard alive.  *)
(*                                                                         *)
(* Forcing a Busy cell whose guard is alive (some Force frame of the cell *)
(* is on a stack or in a captured continuation):                          *)
(*   - by its owner: E04102 (an evaluation in progress or suspended);     *)
(*   - by another thread: wait, unless waiting would close a cycle of     *)
(*     threads waiting for each other, which is E04102 too.               *)
(* A Busy cell whose guard is dead is treated as Pending.                 *)
(*                                                                         *)
(* With DetectWaitCycle = FALSE, TLC finds a deadlock.                    *)
(***************************************************************************)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS Threads, Cells, MaxDepth, MaxResumes, DetectWaitCycle

None == "none"

VARIABLES
  cell,     \* Cells -> {"Pending", "Busy", "Done"}
  owner,    \* Cells -> Threads \cup {None}
  kont,     \* Threads -> stack of frames
  conts,    \* Threads -> set of captured continuations
  resumes,  \* Threads -> number of resumptions
  waiting,  \* Threads -> Cells \cup {None}
  status    \* Threads -> {"run", "finished", "cycle", "suspended", "xcycle"}

vars == <<cell, owner, kont, conts, resumes, waiting, status>>

Force(c) == [k |-> "force", c |-> c]
HandleFrame == [k |-> "handle", c |-> None]

InSeq(f, s) == \E i \in 1..Len(s) : s[i] = f
OnStack(c, t) == InSeq(Force(c), kont[t])
InConts(c, t) == \E s \in conts[t] : InSeq(Force(c), s)
Holds(c, t) == OnStack(c, t) \/ InConts(c, t)
\* The guard of c is alive while some Force frame of c is reachable.
Live(c) == \E t \in Threads : Holds(c, t)

\* The thread whose claim t waits for.  When the cell is finished or its
\* guard dies, the evaluator removes the wait from the shared wait graph
\* before it wakes the waiters, so such a wait has no edge.
WaitsOn(t) == IF waiting[t] = None \/ cell[waiting[t]] = "Done" \/ ~Live(waiting[t])
              THEN None ELSE owner[waiting[t]]

\* Threads reached from u by following "waits for the owner of".
RECURSIVE Chain(_, _)
Chain(u, n) == IF n = 0 \/ u = None THEN {}
               ELSE {u} \cup Chain(WaitsOn(u), n - 1)

LastHandle(s) == CHOOSE i \in 1..Len(s) :
  s[i] = HandleFrame /\ \A j \in (i+1)..Len(s) : s[j] # HandleFrame

Init ==
  /\ cell = [c \in Cells |-> "Pending"]
  /\ owner = [c \in Cells |-> None]
  /\ kont = [t \in Threads |-> <<>>]
  /\ conts = [t \in Threads |-> {}]
  /\ resumes = [t \in Threads |-> 0]
  /\ waiting = [t \in Threads |-> None]
  /\ status = [t \in Threads |-> "run"]

Ready(t) == status[t] = "run" /\ waiting[t] = None

\* An error unwinds the whole evaluation of t: its frames are dropped.
Fail(t, why) ==
  /\ status' = [status EXCEPT ![t] = why]
  /\ kont' = [kont EXCEPT ![t] = <<>>]
  /\ conts' = [conts EXCEPT ![t] = {}]
  /\ UNCHANGED <<cell, owner, resumes, waiting>>

Claim(t, c) ==
  /\ cell' = [cell EXCEPT ![c] = "Busy"]
  /\ owner' = [owner EXCEPT ![c] = t]
  /\ kont' = [kont EXCEPT ![t] = Append(@, Force(c))]
  /\ UNCHANGED <<conts, resumes, waiting, status>>

ForceCell(t, c) ==
  /\ Ready(t)
  /\ Len(kont[t]) < MaxDepth
  /\ cell[c] # "Done"
  /\ IF cell[c] = "Pending" \/ ~Live(c)
     THEN Claim(t, c)
     ELSE IF owner[c] = t
     THEN Fail(t, IF OnStack(c, t) THEN "cycle" ELSE "suspended")
     ELSE IF DetectWaitCycle /\ t \in Chain(owner[c], Cardinality(Threads))
     THEN Fail(t, "xcycle")
     ELSE /\ waiting' = [waiting EXCEPT ![t] = c]
          /\ UNCHANGED <<cell, owner, kont, conts, resumes, status>>

\* A waiting thread retries once the cell is finished or its guard dies.
Wake(t) ==
  /\ status[t] = "run"
  /\ waiting[t] # None
  /\ cell[waiting[t]] = "Done" \/ ~Live(waiting[t])
  /\ waiting' = [waiting EXCEPT ![t] = None]
  /\ UNCHANGED <<cell, owner, kont, conts, resumes, status>>

Complete(t) ==
  /\ Ready(t)
  /\ Len(kont[t]) > 0
  /\ kont[t][Len(kont[t])].k = "force"
  /\ LET c == kont[t][Len(kont[t])].c
     IN /\ cell' = [cell EXCEPT ![c] = "Done"]
        /\ owner' = [owner EXCEPT ![c] = None]
  /\ kont' = [kont EXCEPT ![t] = SubSeq(@, 1, Len(@) - 1)]
  /\ UNCHANGED <<conts, resumes, waiting, status>>

PushHandle(t) ==
  /\ Ready(t)
  /\ Len(kont[t]) < MaxDepth
  /\ kont' = [kont EXCEPT ![t] = Append(@, HandleFrame)]
  /\ UNCHANGED <<cell, owner, conts, resumes, waiting, status>>

PopHandle(t) ==
  /\ Ready(t)
  /\ Len(kont[t]) > 0
  /\ kont[t][Len(kont[t])] = HandleFrame
  /\ kont' = [kont EXCEPT ![t] = SubSeq(@, 1, Len(@) - 1)]
  /\ UNCHANGED <<cell, owner, conts, resumes, waiting, status>>

HasHandle(t) == \E i \in 1..Len(kont[t]) : kont[t][i] = HandleFrame

PerformAbort(t) ==
  /\ Ready(t)
  /\ HasHandle(t)
  /\ kont' = [kont EXCEPT ![t] = SubSeq(@, 1, LastHandle(@) - 1)]
  /\ UNCHANGED <<cell, owner, conts, resumes, waiting, status>>

PerformCapture(t) ==
  /\ Ready(t)
  /\ HasHandle(t)
  /\ conts[t] = {}
  /\ LET i == LastHandle(kont[t])
     IN /\ kont' = [kont EXCEPT ![t] = SubSeq(@, 1, i - 1)]
        /\ conts' = [conts EXCEPT ![t] = {SubSeq(kont[t], i + 1, Len(kont[t]))}]
  /\ UNCHANGED <<cell, owner, resumes, waiting, status>>

Resume(t, s) ==
  /\ Ready(t)
  /\ resumes[t] < MaxResumes
  /\ Len(kont[t]) + 1 + Len(s) <= MaxDepth
  /\ kont' = [kont EXCEPT ![t] = @ \o <<HandleFrame>> \o s]
  /\ resumes' = [resumes EXCEPT ![t] = @ + 1]
  /\ UNCHANGED <<cell, owner, conts, waiting, status>>

DropCont(t, s) ==
  /\ Ready(t)
  /\ conts' = [conts EXCEPT ![t] = @ \ {s}]
  /\ UNCHANGED <<cell, owner, kont, resumes, waiting, status>>

\* The evaluation of t returns; its handlers and continuations are gone.
Finish(t) ==
  /\ Ready(t)
  /\ kont[t] = <<>>
  /\ status' = [status EXCEPT ![t] = "finished"]
  /\ conts' = [conts EXCEPT ![t] = {}]
  /\ UNCHANGED <<cell, owner, kont, resumes, waiting>>

Halted == /\ \A t \in Threads : status[t] # "run"
          /\ UNCHANGED vars

Next ==
  \/ \E t \in Threads :
       \/ \E c \in Cells : ForceCell(t, c)
       \/ Wake(t) \/ Complete(t) \/ PushHandle(t) \/ PopHandle(t)
       \/ PerformAbort(t) \/ PerformCapture(t) \/ Finish(t)
       \/ \E s \in conts[t] : Resume(t, s) \/ DropCont(t, s)
  \/ Halted

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ cell \in [Cells -> {"Pending", "Busy", "Done"}]
  /\ owner \in [Cells -> Threads \cup {None}]
  /\ waiting \in [Threads -> Cells \cup {None}]
  /\ status \in [Threads -> {"run", "finished", "cycle", "suspended", "xcycle"}]

\* Only the owner of a busy cell holds frames that write it.
SingleWriter == \A c \in Cells, t \in Threads :
  Holds(c, t) => cell[c] = "Done" \/ (cell[c] = "Busy" /\ owner[c] = t)

\* Two threads never evaluate the same cell: a new evaluation starts only
\* when no frame of an earlier one is left.
NoConcurrentEvaluation ==
  \A c \in Cells : Cardinality({t \in Threads : Holds(c, t)}) <= 1

\* E04102 from the owner is reported only for its own live evaluation; a
\* cross-thread E04102 only when the waits would form a cycle (checked in
\* ForceCell).  A thread never waits for itself.
NoSelfWait == \A t \in Threads : waiting[t] # None => owner[waiting[t]] # t

\* A finished cell never changes.
DoneIsFinal == [][\A c \in Cells : cell[c] = "Done" => cell'[c] = "Done"]_vars
=============================================================================
