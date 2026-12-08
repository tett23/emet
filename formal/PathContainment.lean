/-
  Formal path containment and bounded-recursion parser termination models (ADR 0009).
  Traces directly to:
  - `src/runtime/mod.rs` (`RuntimeHostHandler`, `resolve_contained_path`)
  - `src/manifest.rs` (`EmetManifest::resolve_entry_file`, `MAX_TOML_DEPTH`)
  - `src/syntax.rs` (`Parser`, `MAX_SYNTAX_DEPTH`)
-/

namespace Emet.PathContainment

/-- Component-wise prefix check matching `Path::starts_with` on normalized segments. -/
def startsWithPath : List String → List String → Bool
  | [], _ => true
  | _ :: _, [] => false
  | r :: rs, p :: ps => r == p && startsWithPath rs ps

theorem startsWithPath_refl (root : List String) : startsWithPath root root = true := by
  induction root with
  | nil => rfl
  | cons r rs ih => simp [startsWithPath, ih]

theorem startsWithPath_append (root tail : List String) :
    startsWithPath root (root ++ tail) = true := by
  induction root with
  | nil => rfl
  | cons r rs ih => simp [startsWithPath, ih]

/-- Relative path normalization that rejects parent traversal (`..`) past the start. -/
def normalizeRelative (acc : List String) : List String → Option (List String)
  | [] => some acc
  | "." :: rest => normalizeRelative acc rest
  | ".." :: rest =>
      match acc.reverse with
      | [] => none
      | _ :: revTail => normalizeRelative revTail.reverse rest
  | seg :: rest => normalizeRelative (acc ++ [seg]) rest

/-- Pure containment resolver for normalized relative paths under `sandboxRoot`. -/
def resolveContained (sandboxRoot raw : List String) : Option (List String) :=
  match normalizeRelative [] raw with
  | none => none
  | some rel =>
      let candidate := sandboxRoot ++ rel
      if startsWithPath sandboxRoot candidate then some candidate else none

theorem resolveContained_contains_root (sandboxRoot raw resolved : List String)
    (h : resolveContained sandboxRoot raw = some resolved) :
    startsWithPath sandboxRoot resolved = true := by
  unfold resolveContained at h
  cases hnorm : normalizeRelative [] raw with
  | none => simp [hnorm] at h
  | some rel =>
      simp [hnorm] at h
      rcases h with ⟨hpre, rfl⟩
      exact hpre

theorem resolveContained_has_prefix (sandboxRoot raw resolved : List String)
    (h : resolveContained sandboxRoot raw = some resolved) :
    ∃ suffix : List String, resolved = sandboxRoot ++ suffix := by
  unfold resolveContained at h
  cases hnorm : normalizeRelative [] raw with
  | none => simp [hnorm] at h
  | some rel =>
      simp [hnorm] at h
      rcases h with ⟨_, rfl⟩
      exact ⟨rel, rfl⟩

/--
  Symlink-aware path resolver bounded by a finite symlink hop budget `hops`.
  At each hop `k + 1 → k`, the remaining hop budget strictly decreases, and at any
  non-symlink segment `pending` strictly shrinks, proving finite termination.
-/
def resolveWithHops (sandboxRoot : List String)
    (symlinkTarget : List String → Option (List String)) :
    Nat → List String → List String → Option (List String)
  | 0, cur, [] =>
      if startsWithPath sandboxRoot cur then some cur else none
  | 0, cur, "." :: rest =>
      resolveWithHops sandboxRoot symlinkTarget 0 cur rest
  | 0, cur, ".." :: rest =>
      match cur.reverse with
      | [] => none
      | _ :: revTail => resolveWithHops sandboxRoot symlinkTarget 0 revTail.reverse rest
  | 0, cur, seg :: rest =>
      let next := cur ++ [seg]
      match symlinkTarget next with
      | some _ => none
      | none => resolveWithHops sandboxRoot symlinkTarget 0 next rest
  | hops + 1, cur, pending =>
      resolveStep hops cur pending
where
  resolveStep (hops : Nat) (cur : List String) : List String → Option (List String)
    | [] =>
        if startsWithPath sandboxRoot cur then some cur else none
    | "." :: rest =>
        resolveStep hops cur rest
    | ".." :: rest =>
        match cur.reverse with
        | [] => none
        | _ :: revTail => resolveStep hops revTail.reverse rest
    | seg :: rest =>
        let next := cur ++ [seg]
        match symlinkTarget next with
        | some target => resolveWithHops sandboxRoot symlinkTarget hops [] (target ++ rest)
        | none => resolveStep hops next rest

private theorem resolveStep_contains_root (sandboxRoot : List String)
    (symlinkTarget : List String → Option (List String))
    (hops : Nat)
    (ihHops : ∀ cur pending resolved,
      resolveWithHops sandboxRoot symlinkTarget hops cur pending = some resolved →
      startsWithPath sandboxRoot resolved = true)
    (cur pending resolved : List String)
    (h : resolveWithHops.resolveStep sandboxRoot symlinkTarget hops cur pending = some resolved) :
    startsWithPath sandboxRoot resolved = true := by
  induction pending generalizing cur with
  | nil =>
      unfold resolveWithHops.resolveStep at h
      simp at h
      rcases h with ⟨hpre, rfl⟩
      exact hpre
  | cons seg rest ihRest =>
      unfold resolveWithHops.resolveStep at h
      by_cases hdot : seg = "."
      · subst hdot
        exact ihRest cur h
      · by_cases hdotdot : seg = ".."
        · subst hdotdot
          simp at h
          cases hrev : cur.reverse with
          | nil => simp [hrev] at h
          | cons hd tl =>
              simp [hrev] at h
              exact ihRest tl.reverse h
        · simp [hdot, hdotdot] at h
          cases horacle : symlinkTarget (cur ++ [seg]) with
          | some target =>
              simp [horacle] at h
              exact ihHops [] (target ++ rest) resolved h
          | none =>
              simp [horacle] at h
              exact ihRest (cur ++ [seg]) h

theorem resolveWithHops_contains_root (sandboxRoot : List String)
    (symlinkTarget : List String → Option (List String))
    (hops : Nat) (cur pending resolved : List String)
    (h : resolveWithHops sandboxRoot symlinkTarget hops cur pending = some resolved) :
    startsWithPath sandboxRoot resolved = true := by
  induction hops generalizing cur pending resolved with
  | zero =>
      induction pending generalizing cur with
      | nil =>
          unfold resolveWithHops at h
          simp at h
          rcases h with ⟨hpre, rfl⟩
          exact hpre
      | cons seg rest ihRest =>
          unfold resolveWithHops at h
          by_cases hdot : seg = "."
          · subst hdot
            exact ihRest cur h
          · by_cases hdotdot : seg = ".."
            · subst hdotdot
              simp at h
              cases hrev : cur.reverse with
              | nil => simp [hrev] at h
              | cons hd tl =>
                  simp [hrev] at h
                  exact ihRest tl.reverse h
            · simp [hdot, hdotdot] at h
              cases horacle : symlinkTarget (cur ++ [seg]) with
              | some _ => simp [horacle] at h
              | none =>
                  simp [horacle] at h
                  exact ihRest (cur ++ [seg]) h
  | succ k ih =>
      unfold resolveWithHops at h
      exact resolveStep_contains_root sandboxRoot symlinkTarget k ih cur pending resolved h

/-- Recursion depth budgets matching `src/manifest.rs` and `src/syntax.rs`. -/
def maxTomlDepth : Nat := 128
def maxSyntaxDepth : Nat := 256

/-- Minimal delimited token stream for modeling nested parser descent. -/
inductive Tok where
  | openDelim
  | closeDelim
  | atom
  deriving DecidableEq, Repr

/-- Explicit outcome of the gas-bounded recursive-descent parser. -/
inductive ParseStatus where
  | ok
  | syntaxError
  | depthExceeded
  deriving DecidableEq, Repr

/--
  Gas-bounded recursive-descent parser matching the recursion guard in
  `TomlParser` (`MAX_TOML_DEPTH`) and `Parser` (`MAX_SYNTAX_DEPTH`).
  Each descent into `openDelim` strictly decreases `gas` from `k + 1` to `k`.
-/
def parseWithGas : Nat → List Tok → (ParseStatus × List Tok)
  | _, [] => (.syntaxError, [])
  | _, .atom :: rest => (.ok, rest)
  | _, .closeDelim :: rest => (.syntaxError, rest)
  | 0, .openDelim :: rest => (.depthExceeded, rest)
  | k + 1, .openDelim :: rest =>
      match parseWithGas k rest with
      | (.ok, .closeDelim :: tail) => (.ok, tail)
      | (.ok, tail) => (.syntaxError, tail)
      | (status, tail) => (status, tail)

theorem descent_gas_strictly_decreasing (k : Nat) : k < k + 1 :=
  Nat.lt_succ_self k

theorem parseWithGas_zero_stops (rest : List Tok) :
    (parseWithGas 0 (.openDelim :: rest)).1 = .depthExceeded :=
  rfl

/-- Builds a balanced nested expression of depth `n`: `open^n ++ [atom] ++ close^n`. -/
def nestDelim : Nat → List Tok
  | 0 => [.atom]
  | n + 1 => [.openDelim] ++ nestDelim n ++ [.closeDelim]

private theorem parseWithGas_nestDelim_aux (n : Nat) (tail : List Tok) :
    parseWithGas n (nestDelim n ++ tail) = (.ok, tail) := by
  induction n generalizing tail with
  | zero => rfl
  | succ k ih =>
      simp only [nestDelim, List.append_assoc, List.cons_append, List.nil_append]
      unfold parseWithGas
      rw [ih (.closeDelim :: tail)]

theorem parseWithGas_accepts_within_bound (n : Nat) :
    parseWithGas n (nestDelim n) = (.ok, []) := by
  simpa using parseWithGas_nestDelim_aux n []

private theorem parseWithGas_exceeds_aux (n : Nat) (tail : List Tok) :
    (parseWithGas n (nestDelim (n + 1) ++ tail)).1 = .depthExceeded := by
  induction n generalizing tail with
  | zero => rfl
  | succ k ih =>
      simp only [nestDelim, List.append_assoc, List.cons_append, List.nil_append]
      unfold parseWithGas
      have hsub := ih (.closeDelim :: tail)
      simp only [nestDelim, List.append_assoc, List.cons_append, List.nil_append] at hsub
      cases hres : parseWithGas k (Tok.openDelim :: (nestDelim k ++ Tok.closeDelim :: Tok.closeDelim :: tail)) with
      | mk status rem =>
          simp [hres] at hsub
          subst hsub
          rfl

theorem parseWithGas_rejects_above_bound (n : Nat) :
    (parseWithGas n (nestDelim (n + 1))).1 = .depthExceeded := by
  simpa using parseWithGas_exceeds_aux n []

/-- Exact TOML boundary (128 accepted, 129 rejected with `depthExceeded`). -/
theorem toml_depth_boundary_verified :
    (parseWithGas maxTomlDepth (nestDelim maxTomlDepth)).1 = .ok ∧
    (parseWithGas maxTomlDepth (nestDelim (maxTomlDepth + 1))).1 = .depthExceeded :=
  ⟨by rw [parseWithGas_accepts_within_bound], parseWithGas_rejects_above_bound maxTomlDepth⟩

/-- Exact Emet syntax boundary (256 accepted, 257 rejected with `depthExceeded`). -/
theorem syntax_depth_boundary_verified :
    (parseWithGas maxSyntaxDepth (nestDelim maxSyntaxDepth)).1 = .ok ∧
    (parseWithGas maxSyntaxDepth (nestDelim (maxSyntaxDepth + 1))).1 = .depthExceeded :=
  ⟨by rw [parseWithGas_accepts_within_bound], parseWithGas_rejects_above_bound maxSyntaxDepth⟩

end Emet.PathContainment
