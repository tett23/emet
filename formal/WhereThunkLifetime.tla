--------------------------- MODULE WhereThunkLifetime ---------------------------
(***************************************************************************)
(* Memo cells of local `where` thunks and `lazy` expressions (Emet ADR    *)
(* 0049) under algebraic effects.  The evaluator moves a cell from        *)
(* Pending to Busy when it starts forcing it, pushes a Force frame, and   *)
(* writes Done when that frame receives a value.  `perform` moves the     *)
(* frames above the innermost handler into a captured continuation.  An   *)
(* abortive handler drops them; a general handler keeps them, may resume  *)
(* them several times (copying the frames), and may drop them later.      *)
(*                                                                         *)
(* With Release = FALSE the model follows the current evaluator; TLC      *)
(* finds a spurious E04102 after an abort.  With Release = TRUE, every    *)
(* step that drops frames returns busy cells that lost their last Force   *)
(* frame to Pending.                                                      *)
(***************************************************************************)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS Cells, MaxDepth, MaxConts, MaxResumes, Release

VARIABLES cell, kont, conts, resumes, err

vars == <<cell, kont, conts, resumes, err>>

Force(c) == [k |-> "force", c |-> c]
HandleFrame == [k |-> "handle", c |-> "none"]
Frames == {Force(c) : c \in Cells} \cup {HandleFrame}

InSeq(f, s) == \E i \in 1..Len(s) : s[i] = f
\* Some frame that will write the result of c is still reachable.
Live(c, k, cs) == InSeq(Force(c), k) \/ \E s \in cs : InSeq(Force(c), s)

ReleaseCells(k, cs) ==
  IF Release
  THEN [c \in Cells |-> IF cell[c] = "Busy" /\ ~Live(c, k, cs) THEN "Pending" ELSE cell[c]]
  ELSE cell

LastHandle(s) == CHOOSE i \in 1..Len(s) :
  s[i] = HandleFrame /\ \A j \in (i+1)..Len(s) : s[j] # HandleFrame

Init ==
  /\ cell = [c \in Cells |-> "Pending"]
  /\ kont = <<>>
  /\ conts = {}
  /\ resumes = 0
  /\ err = "none"

Running == err = "none"

ForceCell(c) ==
  /\ Running
  /\ Len(kont) < MaxDepth
  /\ CASE cell[c] = "Pending" ->
            /\ cell' = [cell EXCEPT ![c] = "Busy"]
            /\ kont' = Append(kont, Force(c))
            /\ UNCHANGED <<conts, resumes, err>>
       [] cell[c] = "Busy" ->
            \* E04102.  A real cycle has the Force frame on the stack; a
            \* suspended one has it in a captured continuation.
            /\ err' = IF InSeq(Force(c), kont) THEN "cycle"
                      ELSE IF Live(c, kont, conts) THEN "suspended"
                      ELSE "spurious"
            /\ UNCHANGED <<cell, kont, conts, resumes>>
       [] cell[c] = "Done" -> FALSE

Complete ==
  /\ Running
  /\ Len(kont) > 0
  /\ kont[Len(kont)].k = "force"
  /\ cell' = [cell EXCEPT ![kont[Len(kont)].c] = "Done"]
  /\ kont' = SubSeq(kont, 1, Len(kont) - 1)
  /\ UNCHANGED <<conts, resumes, err>>

PushHandle ==
  /\ Running
  /\ Len(kont) < MaxDepth
  /\ kont' = Append(kont, HandleFrame)
  /\ UNCHANGED <<cell, conts, resumes, err>>

PopHandle ==
  /\ Running
  /\ Len(kont) > 0
  /\ kont[Len(kont)] = HandleFrame
  /\ kont' = SubSeq(kont, 1, Len(kont) - 1)
  /\ UNCHANGED <<cell, conts, resumes, err>>

HasHandle == \E i \in 1..Len(kont) : kont[i] = HandleFrame

PerformAbort ==
  /\ Running
  /\ HasHandle
  /\ LET pre == SubSeq(kont, 1, LastHandle(kont) - 1)
     IN /\ kont' = pre
        /\ cell' = ReleaseCells(pre, conts)
  /\ UNCHANGED <<conts, resumes, err>>

PerformCapture ==
  /\ Running
  /\ HasHandle
  /\ Cardinality(conts) < MaxConts
  /\ LET i == LastHandle(kont)
     IN /\ kont' = SubSeq(kont, 1, i - 1)
        /\ conts' = conts \cup {SubSeq(kont, i + 1, Len(kont))}
  /\ UNCHANGED <<cell, resumes, err>>

Resume(s) ==
  /\ Running
  /\ resumes < MaxResumes
  /\ Len(kont) + 1 + Len(s) <= MaxDepth
  /\ kont' = kont \o <<HandleFrame>> \o s
  /\ resumes' = resumes + 1
  /\ UNCHANGED <<cell, conts, err>>

DropCont(s) ==
  /\ Running
  /\ conts' = conts \ {s}
  /\ cell' = ReleaseCells(kont, conts \ {s})
  /\ UNCHANGED <<kont, resumes, err>>

Halted == ~Running /\ UNCHANGED vars

Next ==
  \/ \E c \in Cells : ForceCell(c)
  \/ Complete \/ PushHandle \/ PopHandle
  \/ PerformAbort \/ PerformCapture
  \/ \E s \in conts : Resume(s) \/ DropCont(s)
  \/ Halted

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ cell \in [Cells -> {"Pending", "Busy", "Done"}]
  /\ kont \in Seq(Frames)
  /\ err \in {"none", "cycle", "suspended", "spurious"}

\* Every busy cell still has a frame that will finish it.
BusyHasWriter == \A c \in Cells : cell[c] = "Busy" => Live(c, kont, conts)

\* E04102 is raised only for an evaluation in progress or suspended.
NoSpuriousCycle == err # "spurious"

\* A finished cell never changes (call-by-need evaluates a thunk at most
\* once per completed value).
DoneIsFinal == [][\A c \in Cells : cell[c] = "Done" => cell'[c] = "Done"]_vars
=============================================================================
