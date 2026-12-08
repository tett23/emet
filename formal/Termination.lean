/-
  Formal termination model for Emet's `mCore` IR and optimization passes.
  Traces directly to `src/compiler/mcore.rs` (`Purity`, `CoreExpr`, `CoreExpr::size`,
  `optimize_mcore`, `MAX_OPT_PASSES`).
-/

namespace Emet.Compiler

/-- Four-tier purity lattice matching `src/compiler/mcore.rs` (`Purity`). -/
inductive Purity where
  | TotalPure
  | PartialPure
  | ReadOnlyEffect
  | MutOrHostEffect
  deriving DecidableEq, Repr

def Purity.rank : Purity → Nat
  | .TotalPure => 0
  | .PartialPure => 1
  | .ReadOnlyEffect => 2
  | .MutOrHostEffect => 3

/-- Lattice join (`Purity::join` in `src/compiler/mcore.rs`). -/
def Purity.join (a b : Purity) : Purity :=
  if a.rank ≥ b.rank then a else b

theorem purity_join_idem (a : Purity) : a.join a = a := by
  cases a <;> rfl

theorem purity_join_comm (a b : Purity) : a.join b = b.join a := by
  cases a <;> cases b <;> rfl

/-- Core expression kernel matching `CoreExpr` in `src/compiler/mcore.rs`. -/
inductive CoreExpr where
  | var (name : String)
  | lit (n : Int)
  | letE (name : String) (purity : Purity) (val body : CoreExpr)
  | letThunk (name : String) (val body : CoreExpr)
  | ifE (cond thenBr elseBr : CoreExpr)
  | app (fn : String) (arg : CoreExpr) (isTail : Bool)
  deriving Repr

/-- Decreasing structural size measure matching `CoreExpr::size` in `src/compiler/mcore.rs`. -/
def CoreExpr.size : CoreExpr → Nat
  | .var _ => 1
  | .lit _ => 1
  | .letE _ _ val body => 1 + val.size + body.size
  | .letThunk _ val body => 1 + val.size + body.size
  | .ifE c t e => 1 + c.size + t.size + e.size
  | .app _ arg _ => 1 + arg.size

theorem coreSize_pos (e : CoreExpr) : 0 < e.size := by
  cases e <;> simp [CoreExpr.size] <;> omega

/-- Checks whether `target` occurs free in `e` (`expr_mentions_var`). -/
def mentionsVar : CoreExpr → String → Bool
  | .var name, target => name == target
  | .lit _, _ => false
  | .letE name _ val body, target =>
      mentionsVar val target || (name != target && mentionsVar body target)
  | .letThunk name val body, target =>
      mentionsVar val target || (name != target && mentionsVar body target)
  | .ifE c t e, target =>
      mentionsVar c target || mentionsVar t target || mentionsVar e target
  | .app fn arg _, target =>
      fn == target || mentionsVar arg target

/-- Single structural dead-let / constant-if pass (`optimize_expr`). -/
def optimizeStep : CoreExpr → CoreExpr
  | .letE name purity val body =>
      let v' := optimizeStep val
      let b' := optimizeStep body
      if purity == .TotalPure && !mentionsVar b' name then b'
      else .letE name purity v' b'
  | .letThunk name val body =>
      .letThunk name (optimizeStep val) (optimizeStep body)
  | .ifE cond thenBr elseBr =>
      .ifE (optimizeStep cond) (optimizeStep thenBr) (optimizeStep elseBr)
  | .app fn arg isTail =>
      .app fn (optimizeStep arg) isTail
  | e => e

theorem optimizeStep_size_le (e : CoreExpr) : (optimizeStep e).size ≤ e.size := by
  induction e with
  | var _ => simp [optimizeStep]
  | lit _ => simp [optimizeStep]
  | letE name purity val body ihv ihb =>
      simp only [optimizeStep]
      split
      · exact Nat.le_trans ihb (by simp only [CoreExpr.size]; omega)
      · simp only [CoreExpr.size]
        omega
  | letThunk name val body ihv ihb =>
      simp [optimizeStep, CoreExpr.size]
      omega
  | ifE c t e ihc iht ihe =>
      simp [optimizeStep, CoreExpr.size]
      omega
  | app fn arg isTail iha =>
      simp [optimizeStep, CoreExpr.size]
      omega

/-- Bounded pass driver matching `MAX_OPT_PASSES = 4` in `src/compiler/mcore.rs`. -/
def optimizeBounded : Nat → CoreExpr → CoreExpr
  | 0, e => e
  | fuel + 1, e =>
      let e' := optimizeStep e
      optimizeBounded fuel e'

theorem optimizeBounded_termination (fuel : Nat) (e : CoreExpr) :
    (optimizeBounded fuel e).size ≤ e.size := by
  induction fuel generalizing e with
  | zero => exact Nat.le_refl _
  | succ k ih =>
      simp only [optimizeBounded]
      exact Nat.le_trans (ih (optimizeStep e)) (optimizeStep_size_le e)

end Emet.Compiler
