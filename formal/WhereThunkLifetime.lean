/-
  Memo cells of local `where` thunks and `lazy` expressions (Emet ADR 0049)
  under algebraic effects.

  The evaluator moves a cell from `pending` to `busy` when it starts forcing
  it, pushes a `force` frame for the cell, and writes `done` when that frame
  receives a value.  `perform` moves the frames above the innermost handler
  into a captured continuation.  An abortive handler drops them; a general
  handler keeps them and may resume them any number of times.

  `Live s c` says that some frame that will write the result of cell `c` is
  still reachable: on the current stack or in a captured continuation.
  `Inv` says that every busy cell is live.  When `Inv` holds, `E04102`
  (forcing a busy cell) is raised only while an evaluation of that cell is in
  progress or suspended.

  * `current_abort_breaks_inv` shows that the current evaluator breaks `Inv`:
    an abort inside a forced thunk leaves the cell busy with no frame left to
    finish it, so the next force of the cell reports a cycle that does not
    exist.
  * `step_preserves_inv` shows that the evaluator keeps `Inv` when every step
    that drops frames returns orphaned busy cells to `pending`.
  * `no_cycle_without_back_edge` is the ownership argument of ADR 0049 I1:
    when every strong edge except a finished cell's value points to an object
    of lower rank, no strong cycle exists, so reference counting frees a
    local frame once nothing outside refers to it.
  * `add_wait_keeps_acyclic` shows that, with several evaluator threads,
    checking the chain of waits before waiting keeps the waits free of
    cycles, so threads never wait for each other forever.
-/

theorem mem_app {α : Type} (x : α) :
    ∀ (l₁ l₂ : List α), x ∈ l₁ ++ l₂ ↔ x ∈ l₁ ∨ x ∈ l₂
  | [], l₂ => ⟨fun h => Or.inr h, fun h => h.elim (fun h => nomatch h) id⟩
  | y :: l₁, l₂ => by
    show x ∈ y :: (l₁ ++ l₂) ↔ x ∈ y :: l₁ ∨ x ∈ l₂
    rw [List.mem_cons, List.mem_cons, mem_app x l₁ l₂]
    exact ⟨fun h => h.elim (fun h => Or.inl (Or.inl h))
              (fun h => h.elim (fun h => Or.inl (Or.inr h)) Or.inr),
           fun h => h.elim (fun h => h.elim Or.inl (fun h => Or.inr (Or.inl h)))
              (fun h => Or.inr (Or.inr h))⟩

theorem mem_one {α : Type} (x y : α) : x ∈ [y] ↔ x = y := by
  rw [List.mem_cons]
  exact ⟨fun h => h.elim id (fun h => nomatch h), Or.inl⟩

inductive CellState where
  | pending
  | busy
  | done
  deriving DecidableEq

inductive Frame where
  | force (c : Nat)
  | handle
  | other
  deriving DecidableEq

structure St where
  cells : Nat → CellState
  kont  : List Frame
  conts : List (List Frame)

def Live (s : St) (c : Nat) : Prop :=
  Frame.force c ∈ s.kont ∨ ∃ k, k ∈ s.conts ∧ Frame.force c ∈ k

def Inv (s : St) : Prop :=
  ∀ c, s.cells c = CellState.busy → Live s c

def setCell (f : Nat → CellState) (c : Nat) (v : CellState) : Nat → CellState :=
  fun d => if d = c then v else f d

/-- Return every busy cell that lost its last writer to `pending`. -/
noncomputable def release (s : St) : St :=
  open Classical in
  { s with cells := fun c =>
      if s.cells c = CellState.busy ∧ ¬ Live s c then CellState.pending else s.cells c }

/-- Steps of the evaluator, with orphaned cells released (the fixed design). -/
inductive Step : St → St → Prop where
  | forcePending (s : St) (c : Nat) :
      s.cells c = CellState.pending →
      Step s { s with cells := setCell s.cells c CellState.busy,
                      kont := s.kont ++ [Frame.force c] }
  | complete (s : St) (pre : List Frame) (c : Nat) :
      s.kont = pre ++ [Frame.force c] →
      Step s { s with cells := setCell s.cells c CellState.done, kont := pre }
  | pushFrame (s : St) (f : Frame) :
      (∀ c, f ≠ Frame.force c) →
      Step s { s with kont := s.kont ++ [f] }
  | popFrame (s : St) (pre : List Frame) (f : Frame) :
      s.kont = pre ++ [f] → (∀ c, f ≠ Frame.force c) →
      Step s (release { s with kont := pre })
  | performCapture (s : St) (pre cap : List Frame) :
      s.kont = pre ++ Frame.handle :: cap →
      Step s { s with kont := pre, conts := cap :: s.conts }
  | performAbort (s : St) (pre cap : List Frame) :
      s.kont = pre ++ Frame.handle :: cap →
      Step s (release { s with kont := pre })
  | resume (s : St) (k : List Frame) :
      k ∈ s.conts →
      Step s { s with kont := s.kont ++ Frame.handle :: k }
  | dropCont (s : St) (before after : List (List Frame)) (k : List Frame) :
      s.conts = before ++ k :: after →
      Step s (release { s with conts := before ++ after })

theorem release_inv (s : St) : Inv (release s) := by
  intro c h
  unfold release at h
  simp only at h
  by_cases hc : s.cells c = CellState.busy ∧ ¬ Live s c
  · rw [if_pos hc] at h
    cases h
  · rw [if_neg hc] at h
    exact Classical.byContradiction fun hl => hc ⟨h, hl⟩

theorem live_append_force (s : St) (c d : Nat) :
    Live s d → Frame.force d ∈ s.kont ++ [Frame.force c] ∨
      ∃ k, k ∈ s.conts ∧ Frame.force d ∈ k := by
  intro h
  cases h with
  | inl h => exact Or.inl ((mem_app _ _ _).mpr (Or.inl h))
  | inr h => exact Or.inr h

theorem step_preserves_inv (s t : St) (hs : Inv s) (hst : Step s t) : Inv t := by
  cases hst with
  | forcePending c _ =>
    intro d hd
    simp only [setCell] at hd
    by_cases hdc : d = c
    · subst hdc
      exact Or.inl ((mem_app _ _ _).mpr (Or.inr ((mem_one _ _).mpr rfl)))
    · rw [if_neg hdc] at hd
      exact live_append_force s c d (hs d hd)
  | complete pre c hk =>
    intro d hd
    simp only [setCell] at hd
    by_cases hdc : d = c
    · rw [if_pos hdc] at hd
      cases hd
    · rw [if_neg hdc] at hd
      cases hs d hd with
      | inl h =>
        rw [hk] at h
        cases (mem_app _ _ _).mp h with
        | inl h => exact Or.inl h
        | inr h =>
          have : Frame.force d = Frame.force c := (mem_one _ _).mp h
          cases this
          exact absurd rfl hdc
      | inr h => exact Or.inr h
  | pushFrame f _ =>
    intro d hd
    cases hs d hd with
    | inl h => exact Or.inl ((mem_app _ _ _).mpr (Or.inl h))
    | inr h => exact Or.inr h
  | popFrame _ _ _ _ => exact release_inv _
  | performCapture pre cap hk =>
    intro d hd
    cases hs d hd with
    | inl h =>
      rw [hk] at h
      cases (mem_app _ _ _).mp h with
      | inl h => exact Or.inl h
      | inr h =>
        cases List.mem_cons.mp h with
        | inl h => cases h
        | inr h => exact Or.inr ⟨cap, List.mem_cons_self _ _, h⟩
    | inr h =>
      obtain ⟨k, hk', hm⟩ := h
      exact Or.inr ⟨k, List.mem_cons_of_mem _ hk', hm⟩
  | performAbort _ _ _ => exact release_inv _
  | resume k _ =>
    intro d hd
    cases hs d hd with
    | inl h => exact Or.inl ((mem_app _ _ _).mpr (Or.inl h))
    | inr h => exact Or.inr h
  | dropCont _ _ _ _ => exact release_inv _

/-- Forcing a busy cell (`E04102`) under `Inv` meets a live writer. -/
theorem cycle_error_has_writer (s : St) (c : Nat) (hs : Inv s)
    (hb : s.cells c = CellState.busy) : Live s c :=
  hs c hb

/-- The current evaluator: an abort drops the captured frames and keeps every cell. -/
def currentAbort (s : St) (pre : List Frame) : St :=
  { s with kont := pre }

def s0 : St :=
  { cells := fun _ => CellState.pending, kont := [Frame.handle], conts := [] }

def s1 : St :=
  { cells := setCell s0.cells 0 CellState.busy, kont := s0.kont ++ [Frame.force 0], conts := [] }

theorem s1_inv : Inv s1 := by
  intro c _
  show Frame.force c ∈ [Frame.handle, Frame.force 0] ∨ _
  by_cases hc : c = 0
  · subst hc
    exact Or.inl (List.mem_cons_of_mem _ ((mem_one _ _).mpr rfl))
  · have : s1.cells c = CellState.pending := by
      show (if c = 0 then CellState.busy else CellState.pending) = CellState.pending
      rw [if_neg hc]
    rename_i h
    rw [this] at h
    cases h

/-- `handle (force x) with { abort _ -> ... }` where `x` performs `abort`. -/
theorem current_abort_breaks_inv : Inv s1 ∧ ¬ Inv (currentAbort s1 []) := by
  refine ⟨s1_inv, ?_⟩
  intro h
  have hb : (currentAbort s1 []).cells 0 = CellState.busy := rfl
  cases h 0 hb with
  | inl h => cases h
  | inr h =>
    obtain ⟨k, hk, _⟩ := h
    cases hk

/-! Ownership of local frames (ADR 0049 I1). -/

/-- A strong path of length at least one in a graph of `Rc` edges. -/
inductive Path (edge : Nat → Nat → Prop) : Nat → Nat → Prop where
  | single (a b : Nat) : edge a b → Path edge a b
  | cons (a b c : Nat) : edge a b → Path edge b c → Path edge a c

theorem path_decreases (edge : Nat → Nat → Prop) (rank : Nat → Nat)
    (h : ∀ a b, edge a b → rank b < rank a) :
    ∀ a b, Path edge a b → rank b < rank a := by
  intro a b p
  induction p with
  | single a b e => exact h a b e
  | cons a b c e _ ih => exact Nat.lt_trans ih (h a b e)

/-- If every strong edge lowers the rank, no object reaches itself. -/
theorem no_cycle_without_back_edge (edge : Nat → Nat → Prop) (rank : Nat → Nat)
    (h : ∀ a b, edge a b → rank b < rank a) (a : Nat) : ¬ Path edge a a :=
  fun p => Nat.lt_irrefl _ (path_decreases edge rank h a a p)

/-! Waits between threads (ADR 0081, several evaluator threads).

  `w t = some u` says that thread `t` waits for a cell claimed by thread `u`.
  A thread waits for at most one cell, so `w` is a function.  Before `t`
  starts to wait for `u`, the evaluator follows the waits from `u`; if they
  reach `t`, it reports `E04102` instead of waiting.  The theorems below show
  that this check keeps the waits free of cycles for any number of threads,
  so the threads never wait for each other forever. -/

/-- `Reach w a b`: following the waits from `a` reaches `b` (zero or more steps). -/
inductive Reach (w : Nat → Option Nat) : Nat → Nat → Prop where
  | refl (a : Nat) : Reach w a a
  | step (a z b : Nat) : w a = some z → Reach w z b → Reach w a b

/-- A cycle of waits through `a`. -/
def WaitCycle (w : Nat → Option Nat) (a : Nat) : Prop :=
  ∃ z, w a = some z ∧ Reach w z a

theorem reach_trans (w : Nat → Option Nat) (a b c : Nat) :
    Reach w a b → Reach w b c → Reach w a c := by
  intro h1 h2
  induction h1 with
  | refl _ => exact h2
  | step a z _ hz _ ih => exact Reach.step a z c hz (ih h2)

def addWait (w : Nat → Option Nat) (t u : Nat) : Nat → Option Nat :=
  fun x => if x = t then some u else w x

theorem reach_add_split (w : Nat → Option Nat) (t u : Nat) (a b : Nat) :
    Reach (addWait w t u) a b →
      Reach w a b ∨ (Reach w a t ∧ Reach (addWait w t u) u b) := by
  intro h
  induction h with
  | refl a => exact Or.inl (Reach.refl a)
  | step a z b hz hzb ih =>
    by_cases hat : a = t
    · subst hat
      have : z = u := by
        simp only [addWait, if_pos rfl] at hz
        exact (Option.some.inj hz).symm
      subst this
      exact Or.inr ⟨Reach.refl _, hzb⟩
    · have hw : w a = some z := by
        simp only [addWait, if_neg hat] at hz
        exact hz
      cases ih with
      | inl h => exact Or.inl (Reach.step a z b hw h)
      | inr h => exact Or.inr ⟨Reach.step a z t hw h.1, h.2⟩

theorem reach_add_to_target (w : Nat → Option Nat) (t u a : Nat) :
    Reach (addWait w t u) a t → Reach w a t := by
  intro h
  cases reach_add_split w t u a t h with
  | inl h => exact h
  | inr h => exact h.1

/-- Waiting only when the waits from `u` do not reach `t` keeps them acyclic. -/
theorem add_wait_keeps_acyclic (w : Nat → Option Nat) (t u : Nat)
    (hacyc : ∀ a, ¬ WaitCycle w a) (hidle : w t = none)
    (hcheck : ¬ Reach w u t) : ∀ a, ¬ WaitCycle (addWait w t u) a := by
  intro a ⟨z, hz, hza⟩
  by_cases hat : a = t
  · subst hat
    have : z = u := by
      simp only [addWait, if_pos rfl] at hz
      exact (Option.some.inj hz).symm
    subst this
    exact hcheck (reach_add_to_target w a z z hza)
  · have hw : w a = some z := by
      simp only [addWait, if_neg hat] at hz
      exact hz
    cases reach_add_split w t u z a hza with
    | inl h => exact hacyc a ⟨z, hw, h⟩
    | inr h =>
      obtain ⟨hzt, hua⟩ := h
      cases reach_add_split w t u u a hua with
      | inl hua' =>
        exact hcheck (reach_trans w u a t hua' (Reach.step a z t hw hzt))
      | inr h => exact hcheck h.1

/-- A thread that stops waiting removes its only wait, which keeps them acyclic. -/
theorem remove_wait_keeps_acyclic (w : Nat → Option Nat) (t : Nat)
    (hacyc : ∀ a, ¬ WaitCycle w a) :
    ∀ a, ¬ WaitCycle (fun x => if x = t then none else w x) a := by
  have lift : ∀ a b, Reach (fun x => if x = t then none else w x) a b → Reach w a b := by
    intro a b h
    induction h with
    | refl a => exact Reach.refl a
    | step a z b hz _ ih =>
      by_cases hat : a = t
      · simp only [if_pos hat] at hz
      · simp only [if_neg hat] at hz
        exact Reach.step a z b hz ih
  intro a ⟨z, hz, hza⟩
  by_cases hat : a = t
  · simp only [if_pos hat] at hz
  · simp only [if_neg hat] at hz
    exact hacyc a ⟨z, hz, lift z a hza⟩
