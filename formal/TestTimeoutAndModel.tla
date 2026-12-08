----------------------- MODULE TestTimeoutAndModel -----------------------
(*
  TLA+ specification of Emet's parallel state-machine linearizability verifier
  with return-value oracle checking (`src/testing/state_machine.rs`, ADR 0014 I2)
  and bounded branch termination.
*)
EXTENDS Naturals, Sequences

CONSTANTS
  InitState,   \* Initial integer model state
  WrongOutput  \* Adversarial bogus output value outside faithful model range

Commands == {"inc", "dec"}

Require(s, cmd) ==
  IF cmd = "inc" THEN s < 3
  ELSE IF cmd = "dec" THEN s > 0
  ELSE FALSE

ModelUpdate(s, cmd) ==
  IF cmd = "inc" THEN s + 1
  ELSE IF cmd = "dec" THEN s - 1
  ELSE s

ModelOutput(s, cmd) == ModelUpdate(s, cmd)

(* Bounded recursive linearizability check matching `has_valid_interleaving`:
   verifies both `Require(s, cmd)` AND `ModelOutput(s, cmd) = observed`. *)
RECURSIVE HasValidInterleaving(_, _, _, _, _)
HasValidInterleaving(s, cmdsA, outsA, cmdsB, outsB) ==
  IF Len(cmdsA) = 0 /\ Len(cmdsB) = 0 THEN TRUE
  ELSE
    \/ /\ Len(cmdsA) > 0
       /\ Require(s, Head(cmdsA))
       /\ ModelOutput(s, Head(cmdsA)) = Head(outsA)
       /\ HasValidInterleaving(
            ModelUpdate(s, Head(cmdsA)),
            Tail(cmdsA), Tail(outsA),
            cmdsB, outsB)
    \/ /\ Len(cmdsB) > 0
       /\ Require(s, Head(cmdsB))
       /\ ModelOutput(s, Head(cmdsB)) = Head(outsB)
       /\ HasValidInterleaving(
            ModelUpdate(s, Head(cmdsB)),
            cmdsA, outsA,
            Tail(cmdsB), Tail(outsB))

VARIABLES
  realState,  \* Concurrent real system counter state
  branchA,    \* Planned command sequence for branch A (length 2)
  branchB,    \* Planned command sequence for branch B (length 2)
  idxA,       \* Next command index in branchA
  idxB,       \* Next command index in branchB
  outsA,      \* Observed outputs from branch A
  outsB,      \* Observed outputs from branch B
  phase,      \* "running" | "checked"
  accepted    \* Verifier verdict when phase = "checked"

vars == <<realState, branchA, branchB, idxA, idxB, outsA, outsB, phase, accepted>>

TypeInvariant ==
  /\ realState \in 0..4
  /\ idxA \in 1..3
  /\ idxB \in 1..3
  /\ phase \in {"running", "checked"}
  /\ accepted \in BOOLEAN

Init ==
  /\ realState = InitState
  /\ branchA \in {<<"inc", "inc">>, <<"inc", "dec">>}
  /\ branchB \in {<<"inc", "dec">>, <<"dec", "inc">>}
  /\ idxA = 1
  /\ idxB = 1
  /\ outsA = <<>>
  /\ outsB = <<>>
  /\ phase = "running"
  /\ accepted = FALSE

StepA(faithful) ==
  /\ phase = "running"
  /\ idxA <= Len(branchA)
  /\ LET cmd == branchA[idxA]
         nextS == IF Require(realState, cmd) THEN ModelUpdate(realState, cmd) ELSE realState
         obs == IF faithful THEN ModelOutput(realState, cmd) ELSE WrongOutput
     IN /\ realState' = nextS
        /\ outsA' = Append(outsA, obs)
        /\ idxA' = idxA + 1
        /\ UNCHANGED <<branchA, branchB, idxB, outsB, phase, accepted>>

StepB(faithful) ==
  /\ phase = "running"
  /\ idxB <= Len(branchB)
  /\ LET cmd == branchB[idxB]
         nextS == IF Require(realState, cmd) THEN ModelUpdate(realState, cmd) ELSE realState
         obs == IF faithful THEN ModelOutput(realState, cmd) ELSE WrongOutput
     IN /\ realState' = nextS
        /\ outsB' = Append(outsB, obs)
        /\ idxB' = idxB + 1
        /\ UNCHANGED <<branchA, branchB, idxA, outsA, phase, accepted>>

CheckLinearizable ==
  /\ phase = "running"
  /\ idxA = Len(branchA) + 1
  /\ idxB = Len(branchB) + 1
  /\ phase' = "checked"
  /\ accepted' = HasValidInterleaving(InitState, branchA, outsA, branchB, outsB)
  /\ UNCHANGED <<realState, branchA, branchB, idxA, idxB, outsA, outsB>>

Done ==
  /\ phase = "checked"
  /\ UNCHANGED vars

Progress ==
  \/ \E f \in BOOLEAN : StepA(f)
  \/ \E f \in BOOLEAN : StepB(f)
  \/ CheckLinearizable

Next ==
  \/ Progress
  \/ Done

Spec == Init /\ [][Next]_vars /\ WF_vars(Progress)

(* Safety: Whenever `check_state_machine_parallel` accepts, every observed output
   aligns with a linearizable model transition sequence (ADR 0014 I2). *)
ModelOutputMatches ==
  (phase = "checked" /\ accepted) =>
    HasValidInterleaving(InitState, branchA, outsA, branchB, outsB)

(* Safety: An adversarial `Ok(wrong_val)` output is never falsely accepted. *)
OutputMismatchRejected ==
  (phase = "checked" /\ (\E i \in 1..Len(outsA) : outsA[i] = WrongOutput)) => ~accepted

ModelCheckTerminates == <>(phase = "checked")

DefaultInitState == 1
DefaultWrongOutput == 99

=============================================================================
