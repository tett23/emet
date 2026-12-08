/-
  Formal model for Emet's lossless CST formatter (`src/fmt.rs`, ADR 0019).
  Verifies termination and idempotence (`fmt (fmt x) = fmt x`) for:
  1. Blank-line compression (`squeezeBlanks`): drop leading/trailing blanks and
     collapse consecutive blank lines to at most one via `pendingBlank` state.
  2. 2-space layout / indentation (`layoutStep` / `layoutLines`): `SepNl` items,
     `Nl` / guard continuation lines, block `{` / `}` matching, and even-indent preservation.
  3. Effect-row sorting (`sortEff` / `sortEffectRow`): deterministic lexicographical
     order over concrete effect keys while preserving an optional open row tail.
-/

namespace Emet.Fmt

-- ============================================================================
-- 1. Blank-Line Compression (`squeezeBlanks`)
-- ============================================================================

/-- Abstract formatted line: either a blank line or a code line with indent and token payload. -/
inductive FmtLine where
  | blank
  | code (indent : Nat) (toks : List Nat)
  deriving DecidableEq, Repr

/--
  Emits non-leading lines with `pendingBlank` state matching `src/fmt.rs`:
  consecutive `.blank` items collapse into a single `pendingBlank = true`,
  trailing blanks at `[]` are dropped, and `.blank` is emitted only before a
  subsequent `.code` line.
-/
def emitLines : Bool → List FmtLine → List FmtLine
  | _, [] => []
  | _, .blank :: rest => emitLines true rest
  | true, .code i toks :: rest => .blank :: .code i toks :: emitLines false rest
  | false, .code i toks :: rest => .code i toks :: emitLines false rest

/-- Full blank-line compression matching `src/fmt.rs`. -/
def squeezeBlanks : List FmtLine → List FmtLine
  | [] => []
  | .blank :: rest => squeezeBlanks rest
  | .code i toks :: rest => .code i toks :: emitLines false rest

private theorem emitLines_emitLines_false :
    ∀ (b : Bool) (xs : List FmtLine), emitLines false (emitLines b xs) = emitLines b xs := by
  intro b xs
  induction xs generalizing b with
  | nil => cases b <;> rfl
  | cons y rest ih =>
      cases y with
      | blank =>
          cases b <;> simp only [emitLines] <;> exact ih true
      | code i toks =>
          cases b with
          | false =>
              simp only [emitLines]
              exact congrArg (.code i toks :: ·) (ih false)
          | true =>
              simp only [emitLines]
              exact congrArg (.blank :: .code i toks :: ·) (ih false)

/-- Blank-line compression is strictly idempotent (`squeezeBlanks (squeezeBlanks xs) = squeezeBlanks xs`). -/
theorem squeezeBlanks_idempotent (xs : List FmtLine) :
    squeezeBlanks (squeezeBlanks xs) = squeezeBlanks xs := by
  induction xs with
  | nil => rfl
  | cons x rest ih =>
      cases x with
      | blank => exact ih
      | code i toks =>
          simp only [squeezeBlanks]
          exact congrArg (.code i toks :: ·) (emitLines_emitLines_false false rest)

-- ============================================================================
-- 2. 2-Space Layout and Block Indentation (`layoutStep` / `layoutLines`)
-- ============================================================================

/-- Line role classified by shared `SepNl`/`Nl` and block `{` / `}` rules. -/
inductive LineRole where
  | item
  | cont
  | closeBlock
  deriving DecidableEq, Repr

/-- Abstract source line with structural role, block-open flag, indent, and tokens. -/
structure RawLine where
  role : LineRole
  opensBlock : Bool
  indent : Nat
  toks : List Nat
  deriving DecidableEq, Repr

/-- Base block indent (`0` at top level, `openInd + 2` inside a block). -/
def baseIndent : List Nat → Nat
  | [] => 0
  | openInd :: _ => openInd + 2

/-- Computes the canonical 2-space indent of a line from the enclosing block stack and role. -/
def computeLineIndent (stack : List Nat) : LineRole → Nat
  | .closeBlock =>
      match stack with
      | [] => 0
      | openInd :: _ => openInd
  | .item => baseIndent stack
  | .cont => baseIndent stack + 2

/-- Pops the top block indent when closing a block. -/
def popOnClose (role : LineRole) (stack : List Nat) : List Nat :=
  match role with
  | .closeBlock =>
      match stack with
      | [] => []
      | _ :: tl => tl
  | _ => stack

/-- Updates the enclosing block stack after laying out one line. -/
def nextStack (stack : List Nat) (lineInd : Nat) (role : LineRole) (opensBlock : Bool) :
    List Nat :=
  let popped := popOnClose role stack
  if opensBlock then lineInd :: popped else popped

/-- Structurally recursive 2-space layout pass matching `layout_and_render` in `src/fmt.rs`. -/
def layoutStep (stack : List Nat) : List RawLine → List RawLine
  | [] => []
  | l :: rest =>
      let ind := computeLineIndent stack l.role
      let stack' := nextStack stack ind l.role l.opensBlock
      { l with indent := ind } :: layoutStep stack' rest

/-- Top-level layout pass starting with an empty block stack. -/
def layoutLines : List RawLine → List RawLine :=
  layoutStep []

/-- Every computed indent is even (a multiple of 2 spaces) when stack entries are even. -/
theorem computeLineIndent_even (stack : List Nat) (role : LineRole)
    (hstack : ∀ n ∈ stack, n % 2 = 0) :
    computeLineIndent stack role % 2 = 0 := by
  cases role with
  | closeBlock =>
      cases stack with
      | nil => decide
      | cons hd tl =>
          simp only [computeLineIndent]
          exact hstack hd (List.mem_cons_self _ _)
  | item =>
      cases stack with
      | nil => decide
      | cons hd tl =>
          simp only [computeLineIndent, baseIndent]
          have h := hstack hd (List.mem_cons_self _ _)
          omega
  | cont =>
      cases stack with
      | nil => decide
      | cons hd tl =>
          simp only [computeLineIndent, baseIndent]
          have h := hstack hd (List.mem_cons_self _ _)
          omega

private theorem popOnClose_even (role : LineRole) (stack : List Nat)
    (hstack : ∀ n ∈ stack, n % 2 = 0) :
    ∀ n ∈ popOnClose role stack, n % 2 = 0 := by
  intro n hn
  cases role with
  | closeBlock =>
      cases stack with
      | nil => cases hn
      | cons _ tl => exact hstack n (List.mem_cons_of_mem _ hn)
  | item => exact hstack n hn
  | cont => exact hstack n hn

private theorem nextStack_even (stack : List Nat) (lineInd : Nat) (role : LineRole) (opensBlock : Bool)
    (hstack : ∀ n ∈ stack, n % 2 = 0) (hind : lineInd % 2 = 0) :
    ∀ n ∈ nextStack stack lineInd role opensBlock, n % 2 = 0 := by
  intro n hn
  have hpop := popOnClose_even role stack hstack
  unfold nextStack at hn
  cases opensBlock
  · simp only [ite_false] at hn
    exact hpop n hn
  · simp only [ite_true] at hn
    cases hn with
    | head => exact hind
    | tail _ hm => exact hpop n hm

/-- Layout pass preserves even-numbered (2-space) indentation on all emitted lines. -/
theorem layoutStep_all_even (stack : List Nat) (lines : List RawLine)
    (hstack : ∀ n ∈ stack, n % 2 = 0) :
    ∀ l ∈ layoutStep stack lines, l.indent % 2 = 0 := by
  induction lines generalizing stack with
  | nil =>
      intro l hl
      cases hl
  | cons hd tl ih =>
      intro l hl
      simp only [layoutStep] at hl
      have hind : computeLineIndent stack hd.role % 2 = 0 :=
        computeLineIndent_even stack hd.role hstack
      cases hl with
      | head => exact hind
      | tail _ hmem =>
          exact ih
            (nextStack stack (computeLineIndent stack hd.role) hd.role hd.opensBlock)
            (nextStack_even stack (computeLineIndent stack hd.role) hd.role hd.opensBlock hstack hind)
            l hmem

/-- Layout computation is strictly idempotent (`layoutStep s (layoutStep s xs) = layoutStep s xs`). -/
theorem layoutStep_idempotent (stack : List Nat) (lines : List RawLine) :
    layoutStep stack (layoutStep stack lines) = layoutStep stack lines := by
  induction lines generalizing stack with
  | nil => rfl
  | cons hd tl ih =>
      simp only [layoutStep]
      exact congrArg ({ hd with indent := computeLineIndent stack hd.role } :: ·)
        (ih (nextStack stack (computeLineIndent stack hd.role) hd.role hd.opensBlock))

/-- Top-level 2-space layout is strictly idempotent. -/
theorem layoutLines_idempotent (lines : List RawLine) :
    layoutLines (layoutLines lines) = layoutLines lines :=
  layoutStep_idempotent [] lines

-- ============================================================================
-- 3. Deterministic Effect-Row Sorting (`sortEff` / `sortEffectRow`)
-- ============================================================================

/-- Abstract effect row (`<E1, E2>` or `<E1, E2 | tail>`). -/
structure EffectRow where
  concrete : List Nat
  tail : Option Nat
  deriving DecidableEq, Repr

/-- Sortedness predicate over effect-row keys. -/
def isSorted : List Nat → Bool
  | [] => true
  | [_] => true
  | a :: b :: rest => decide (a ≤ b) && isSorted (b :: rest)

/-- Inserts one effect key into an already-sorted list. -/
def insertEff (x : Nat) : List Nat → List Nat
  | [] => [x]
  | y :: ys => if x ≤ y then x :: y :: ys else y :: insertEff x ys

/-- Insertion sort matching deterministic lexicographical effect-row ordering. -/
def sortEff : List Nat → List Nat
  | [] => []
  | x :: xs => insertEff x (sortEff xs)

/-- Sorts concrete effects in an `EffectRow` while preserving the optional row tail. -/
def sortEffectRow (r : EffectRow) : EffectRow :=
  { r with concrete := sortEff r.concrete }

private theorem insertEff_sorted (x : Nat) (xs : List Nat) (hs : isSorted xs = true) :
    isSorted (insertEff x xs) = true := by
  induction xs with
  | nil => rfl
  | cons y ys ih =>
      cases ys with
      | nil =>
          by_cases hxy : x ≤ y
          · simp [insertEff, hxy, isSorted]
          · have hyx : y ≤ x := by omega
            simp [insertEff, hxy, isSorted, hyx]
      | cons z zs =>
          simp only [isSorted, Bool.and_eq_true, decide_eq_true_eq] at hs
          by_cases hxy : x ≤ y
          · simp [insertEff, hxy, isSorted, hs.1, hs.2]
          · have hyx : y ≤ x := by omega
            have hih := ih hs.2
            simp only [insertEff, hxy, ite_false]
            by_cases hxz : x ≤ z
            · simp only [insertEff, hxz, ite_true] at hih ⊢
              simp [isSorted, hyx, hxz]
              simp [isSorted] at hih
              exact hih.2
            · simp only [insertEff, hxz, ite_false] at hih ⊢
              simp [isSorted, hs.1, hih]

/-- `sortEff` always produces a sorted effect key list. -/
theorem sortEff_sorted (xs : List Nat) : isSorted (sortEff xs) = true := by
  induction xs with
  | nil => rfl
  | cons x xs ih => exact insertEff_sorted x (sortEff xs) ih

private theorem insertEff_eq_of_le (x : Nat) (xs : List Nat) (hs : isSorted (x :: xs) = true) :
    insertEff x xs = x :: xs := by
  cases xs with
  | nil => rfl
  | cons y ys =>
      simp only [isSorted, Bool.and_eq_true, decide_eq_true_eq] at hs
      simp [insertEff, hs.1]

/-- Already-sorted effect lists are fixed points of `sortEff`. -/
theorem sortEff_eq_of_sorted (xs : List Nat) (hs : isSorted xs = true) :
    sortEff xs = xs := by
  induction xs with
  | nil => rfl
  | cons x xs ih =>
      have hs_tail : isSorted xs = true := by
        cases xs with
        | nil => rfl
        | cons y ys =>
            simp only [isSorted, Bool.and_eq_true] at hs
            exact hs.2
      simp only [sortEff, ih hs_tail]
      exact insertEff_eq_of_le x xs hs

/-- Concrete effect sorting is strictly idempotent (`sortEff (sortEff xs) = sortEff xs`). -/
theorem sortEff_idempotent (xs : List Nat) : sortEff (sortEff xs) = sortEff xs :=
  sortEff_eq_of_sorted (sortEff xs) (sortEff_sorted xs)

/-- Effect-row sorting is strictly idempotent (`sortEffectRow (sortEffectRow r) = sortEffectRow r`). -/
theorem sortEffectRow_idempotent (r : EffectRow) :
    sortEffectRow (sortEffectRow r) = sortEffectRow r := by
  simp only [sortEffectRow, sortEff_idempotent]

-- ============================================================================
-- 4. Combined Abstract Formatter (`fmt`) and Idempotence Theorem
-- ============================================================================

/-- Abstract document combining line blanks, layout lines, and effect rows. -/
structure FmtDoc where
  blanks : List FmtLine
  layout : List RawLine
  rows : List EffectRow
  deriving DecidableEq, Repr

/-- Combined abstract formatter matching `src/fmt.rs` (`squeezeBlanks` + `layoutLines` + `sortEffectRow`). -/
def fmt (d : FmtDoc) : FmtDoc :=
  { blanks := squeezeBlanks d.blanks
  , layout := layoutLines d.layout
  , rows := d.rows.map sortEffectRow }

/-- Main idempotence theorem: applying `fmt` twice yields the exact same result (`fmt (fmt d) = fmt d`). -/
theorem fmt_idempotent (d : FmtDoc) : fmt (fmt d) = fmt d := by
  simp only [fmt, squeezeBlanks_idempotent, layoutLines_idempotent, List.map_map]
  congr 1
  induction d.rows with
  | nil => rfl
  | cons r rs ih =>
      simp only [List.map_cons, Function.comp_apply, sortEffectRow_idempotent]
      exact congrArg (sortEffectRow r :: ·) ih

-- ============================================================================
-- 5. Boundary Verification Cases (ADR 0019 I4)
-- ============================================================================

theorem boundary_empty_doc :
    fmt { blanks := [], layout := [], rows := [] } =
      { blanks := [], layout := [], rows := [] } := rfl

theorem boundary_single_item_row :
    sortEffectRow { concrete := [7], tail := none } =
      { concrete := [7], tail := none } := rfl

theorem boundary_consecutive_blanks :
    squeezeBlanks [.blank, .code 0 [1], .blank, .blank, .blank, .code 0 [2], .blank] =
      [.code 0 [1], .blank, .code 0 [2]] := rfl

theorem boundary_already_sorted_row :
    sortEffectRow { concrete := [1, 2, 3], tail := some 9 } =
      { concrete := [1, 2, 3], tail := some 9 } := rfl

end Emet.Fmt
