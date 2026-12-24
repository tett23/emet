/-
  Formal model for Emet's binary `mcore-ir v1`/`v2` (`MCOR`) wire encoding,
  algebraic effect handler classification, and depth bounds (ADR 0016, ADR 0017, ADR 0025).
  Traces directly to `src/compiler/mcore_ir.rs` and `src/effects.rs`:
  - `zigzag_encode` / `zigzag_decode` (`zigzagEncode`, `zigzagDecode`, `zigzag_roundtrip`)
  - `encode_uleb128` / `read_uleb128` (`uleb128Encode`, `uleb128Decode`, `uleb128_roundtrip`)
  - `HandlerKind` / `classify_handler_clause` (`HandlerKind`, `classifyHandlerClause`,
    `handlerKind_exhaustive`, `handlerKind_unique`)
  - `MCORE_MAX_EXPR_DEPTH = 4096` and bounded expression decoding including
    `Closure`, `CallClosure`, `Perform`, `Handle`, `Resume`, `HostOpaqueLit` (23),
    `BigIntLit` (24), `LetRec` (25), `FloatLit` (26), `While` (27), `Throw` (28),
    `TryCatch` (29), `RecordMake` (30), `RecordGet` (31), `RecordSet` (32; ADR 0149),
    and `HostCall` (33)
    (`maxExprDepth`, `decodeExprFuel`, `validHeaderFlags`, `validHostCallFlag`,
    `validValTypeTag`, `validPrimOpTag`, `validInlineHintTag`, `validBigIntWords`)
-/

namespace Emet.McoreIr

-- ============================================================================
-- 1. ZigZag Signed 64-bit / Arbitrary Integer Bijection
-- ============================================================================

/-- Maps an integer `n` to a non-negative integer via ZigZag encoding. -/
def zigzagEncode : Int → Nat
  | Int.ofNat k => 2 * k
  | Int.negSucc k => 2 * k + 1

/-- Inverts `zigzagEncode` on any natural number `u`. -/
def zigzagDecode (u : Nat) : Int :=
  if u % 2 = 0 then Int.ofNat (u / 2) else Int.negSucc (u / 2)

/-- ZigZag decoding is a left inverse of ZigZag encoding for all integers `Int`. -/
theorem zigzag_roundtrip (n : Int) : zigzagDecode (zigzagEncode n) = n := by
  cases n with
  | ofNat k =>
      have hmod : (2 * k) % 2 = 0 := by omega
      have hdiv : (2 * k) / 2 = k := by omega
      simp [zigzagEncode, zigzagDecode, hmod, hdiv]
  | negSucc k =>
      have hmod : (2 * k + 1) % 2 ≠ 0 := by omega
      have hdiv : (2 * k + 1) / 2 = k := by omega
      simp [zigzagEncode, zigzagDecode, hmod, hdiv]

/-- ZigZag encoding is a left inverse of ZigZag decoding for all natural numbers `Nat`. -/
theorem zigzag_encode_decode (u : Nat) : zigzagEncode (zigzagDecode u) = u := by
  by_cases h : u % 2 = 0
  · unfold zigzagDecode
    simp only [h, ↓reduceIte]
    change 2 * (u / 2) = u
    omega
  · unfold zigzagDecode
    simp only [h, ↓reduceIte]
    change 2 * (u / 2) + 1 = u
    omega

-- ============================================================================
-- 2. Bounded Unsigned LEB128 Encoding and Decoding (<= 10 bytes for u64)
-- ============================================================================

/-- Encodes a natural number as unsigned LEB128 bytes with a strict byte budget `fuel`. -/
def uleb128EncodeAux : Nat → Nat → Option (List Nat)
  | 0, _ => none
  | fuel + 1, n =>
      let b := n % 128
      let rest := n / 128
      if rest = 0 then
        some [b]
      else
        match uleb128EncodeAux fuel rest with
        | none => none
        | some bs => some ((b + 128) :: bs)

/-- Encodes a `u64`-bounded integer using at most 10 LEB128 bytes (`128^10 = 2^70 > 2^64`). -/
def uleb128Encode (n : Nat) : Option (List Nat) :=
  uleb128EncodeAux 10 n

/-- Decodes an unsigned LEB128 prefix from `bytes` within a strict byte budget `fuel`. -/
def uleb128DecodeAux : Nat → List Nat → Option (Nat × List Nat)
  | 0, _ => none
  | _, [] => none
  | fuel + 1, b :: bs =>
      if b < 128 then
        some (b, bs)
      else if b < 256 then
        match uleb128DecodeAux fuel bs with
        | none => none
        | some (hi, rest) => some ((b - 128) + 128 * hi, rest)
      else
        none

/-- Decodes an unsigned LEB128 prefix using the 10-byte limit of `BinaryCursor::read_uleb128`. -/
def uleb128Decode (bytes : List Nat) : Option (Nat × List Nat) :=
  uleb128DecodeAux 10 bytes

theorem uleb128EncodeAux_some_of_lt (fuel n : Nat) (hFuel : 0 < fuel) (h : n < 128 ^ fuel) :
    ∃ bytes, uleb128EncodeAux fuel n = some bytes := by
  induction fuel generalizing n with
  | zero =>
      exact False.elim (Nat.not_lt_zero 0 hFuel)
  | succ k ih =>
      unfold uleb128EncodeAux
      by_cases hzero : n / 128 = 0
      · exact ⟨[n % 128], by simp [hzero]⟩
      · cases k with
        | zero =>
            simp only [Nat.pow_one] at h
            have : n / 128 = 0 := Nat.div_eq_of_lt h
            contradiction
        | succ k' =>
            have hk : 0 < k' + 1 := Nat.succ_pos k'
            have hlt : n / 128 < 128 ^ (k' + 1) := by
              rw [Nat.pow_succ, Nat.mul_comm] at h
              exact Nat.div_lt_of_lt_mul h
            obtain ⟨bs, hbs⟩ := ih (n / 128) hk hlt
            exact ⟨(n % 128 + 128) :: bs, by simp [hzero, hbs]⟩

theorem uleb128Aux_roundtrip (fuel n : Nat) (bytes tail : List Nat)
    (hEnc : uleb128EncodeAux fuel n = some bytes) :
    uleb128DecodeAux fuel (bytes ++ tail) = some (n, tail) := by
  induction fuel generalizing n bytes with
  | zero =>
      simp [uleb128EncodeAux] at hEnc
  | succ k ih =>
      unfold uleb128EncodeAux at hEnc
      by_cases hzero : n / 128 = 0
      · have hn128 : n < 128 := by omega
        have hmod : n % 128 = n := Nat.mod_eq_of_lt hn128
        simp only [hzero, ↓reduceIte, Option.some.injEq] at hEnc
        subst bytes
        simp [uleb128DecodeAux, hmod, hn128]
      · simp only [hzero, ↓reduceIte] at hEnc
        cases hsub : uleb128EncodeAux k (n / 128) with
        | none =>
            simp [hsub] at hEnc
        | some bs =>
            simp only [hsub, Option.some.injEq] at hEnc
            subst bytes
            have ihRes := ih (n / 128) bs hsub
            have hmlt : n % 128 < 128 := Nat.mod_lt n (by decide)
            have hb1 : ¬(n % 128 + 128 < 128) := by omega
            have hb2 : n % 128 + 128 < 256 := by omega
            simp [uleb128DecodeAux, hb1, hb2, ihRes]
            omega

/-- Every `u64`-bounded natural number encodes within 10 bytes and decodes identically. -/
theorem uleb128_roundtrip (n : Nat) (tail : List Nat) (hBound : n < 2 ^ 64) :
    ∃ bytes, uleb128Encode n = some bytes ∧ uleb128Decode (bytes ++ tail) = some (n, tail) := by
  have h128 : n < 128 ^ 10 := by
    have hpow : (2 : Nat) ^ 64 ≤ 128 ^ 10 := by decide
    exact Nat.lt_of_lt_of_le hBound hpow
  obtain ⟨bytes, hEnc⟩ := uleb128EncodeAux_some_of_lt 10 n (by decide) h128
  exact ⟨bytes, hEnc, uleb128Aux_roundtrip 10 n bytes tail hEnc⟩

-- ============================================================================
-- 3. Depth-Bounded Expression Decoder Finite Termination (MCORE_MAX_EXPR_DEPTH = 4096)
-- ============================================================================

/-- Maximum expression nesting depth matching `MCORE_MAX_EXPR_DEPTH` in `src/compiler/mcore_ir.rs`. -/
def maxExprDepth : Nat := 4096

/-- Core expression shape modeling leaf, unary, binary, ternary, effect/closure, `LetRec`, `RecordMake`, and `HostCall` nodes. -/
inductive ExprNode where
  | leaf (tag : Nat)
  | unary (tag : Nat) (inner : ExprNode)
  | binary (tag : Nat) (lhs rhs : ExprNode)
  | ternary (tag : Nat) (a b c : ExprNode)
  | performNode (arg : ExprNode)
  | handleNode (body handler ret : ExprNode)
  | closureNode (capture : ExprNode)
  | letRecNode (bindings : List ExprNode) (body : ExprNode)
  | recordMakeNode (fields : List ExprNode)
  | hostCallNode (args : List ExprNode)
  deriving Repr

mutual
  /-- Nesting depth of a decoded `ExprNode`. -/
  def ExprNode.depth : ExprNode → Nat
    | .leaf _ => 1
    | .unary _ inner => 1 + inner.depth
    | .binary _ lhs rhs => 1 + max lhs.depth rhs.depth
    | .ternary _ a b c => 1 + max a.depth (max b.depth c.depth)
    | .performNode arg => 1 + arg.depth
    | .handleNode body handler ret => 1 + max body.depth (max handler.depth ret.depth)
    | .closureNode capture => 1 + capture.depth
    | .letRecNode bindings body => 1 + max (ExprNode.listDepth bindings) body.depth
    | .recordMakeNode fields => 1 + ExprNode.listDepth fields
    | .hostCallNode args => 1 + ExprNode.listDepth args

  /-- Maximum nesting depth across a list of sibling `ExprNode` bindings. -/
  def ExprNode.listDepth : List ExprNode → Nat
    | [] => 0
    | x :: xs => max x.depth (ExprNode.listDepth xs)
end

/-- Helper decoding a fixed number of expression subtrees using `f`. -/
def decodeExprListAux (f : List Nat → Option (ExprNode × List Nat)) :
    Nat → List Nat → Option (List ExprNode × List Nat)
  | 0, tokens => some ([], tokens)
  | count + 1, tokens =>
      match f tokens with
      | none => none
      | some (head, rem1) =>
          match decodeExprListAux f count rem1 with
          | none => none
          | some (tail, rem2) => some (head :: tail, rem2)

theorem decodeExprListAux_depth_le (f : List Nat → Option (ExprNode × List Nat)) (k : Nat)
    (hf : ∀ ts x rem, f ts = some (x, rem) → x.depth ≤ k)
    (count : Nat) (tokens : List Nat) (xs : List ExprNode) (rem : List Nat)
    (h : decodeExprListAux f count tokens = some (xs, rem)) :
    ExprNode.listDepth xs ≤ k := by
  induction count generalizing tokens xs rem with
  | zero =>
      simp only [decodeExprListAux, Option.some.injEq, Prod.mk.injEq] at h
      rcases h with ⟨rfl, _⟩
      simp [ExprNode.listDepth]
  | succ c ih =>
      unfold decodeExprListAux at h
      cases h1 : f tokens with
      | none => simp [h1] at h
      | some res1 =>
          rcases res1 with ⟨hd, r1⟩
          simp only [h1] at h
          cases h2 : decodeExprListAux f c r1 with
          | none => simp [h2] at h
          | some res2 =>
              rcases res2 with ⟨tl, r2⟩
              simp only [h2, Option.some.injEq, Prod.mk.injEq] at h
              rcases h with ⟨rfl, _⟩
              have hhd := hf tokens hd r1 h1
              have htl := ih r1 tl r2 h2
              simp only [ExprNode.listDepth]
              omega

/--
  Fuel-bounded expression decoder matching the iterative stack decoder's depth bound:
  each recursion decrements remaining depth `fuel` by 1 (`fuel + 1 → fuel`), and `fuel = 0`
  immediately rejects with `none`, guaranteeing termination on arbitrary byte streams.
  Covers tags `0..=33` including `Closure` (17), `CallClosure` (18),
  `Perform` (19), `Handle` (20), `Resume` (21), `Assume` (22), `HostOpaqueLit` (23),
  `BigIntLit` (24), `LetRec` (25), `FloatLit` (26), `While` (27), `Throw` (28),
  `TryCatch` (29), `RecordMake` (30), `RecordGet` (31), `RecordSet` (32), and `HostCall` (33).
  Field labels are not modeled. Tags above `33` are rejected with `none`.
-/
def decodeExprFuel : Nat → List Nat → Option (ExprNode × List Nat)
  | 0, _ => none
  | _, [] => none
  | fuel + 1, tag :: rest =>
      if tag ≤ 5 ∨ tag = 23 ∨ tag = 24 ∨ tag = 26 then
        some (.leaf tag, rest)
      else if tag = 8 ∨ tag = 21 ∨ tag = 22 ∨ tag = 28 ∨ tag = 31 then
        match decodeExprFuel fuel rest with
        | none => none
        | some (inner, rem) => some (.unary tag inner, rem)
      else if tag = 6 ∨ tag = 7 ∨ tag = 9 ∨ tag = 18 ∨ tag = 27 ∨ tag = 29 ∨ tag = 32 then
        match decodeExprFuel fuel rest with
        | none => none
        | some (lhs, rem1) =>
            match decodeExprFuel fuel rem1 with
            | none => none
            | some (rhs, rem2) => some (.binary tag lhs rhs, rem2)
      else if tag = 14 then
        match decodeExprFuel fuel rest with
        | none => none
        | some (a, rem1) =>
            match decodeExprFuel fuel rem1 with
            | none => none
            | some (b, rem2) =>
                match decodeExprFuel fuel rem2 with
                | none => none
                | some (c, rem3) => some (.ternary tag a b c, rem3)
      else if tag = 17 then
        match decodeExprFuel fuel rest with
        | none => none
        | some (cap, rem) => some (.closureNode cap, rem)
      else if tag = 19 then
        match decodeExprFuel fuel rest with
        | none => none
        | some (arg, rem) => some (.performNode arg, rem)
      else if tag = 20 then
        match decodeExprFuel fuel rest with
        | none => none
        | some (body, rem1) =>
            match decodeExprFuel fuel rem1 with
            | none => none
            | some (h, rem2) =>
                match decodeExprFuel fuel rem2 with
                | none => none
                | some (r, rem3) => some (.handleNode body h r, rem3)
      else if tag = 25 then
        match rest with
        | [] => none
        | count :: rem0 =>
            match decodeExprListAux (decodeExprFuel fuel) count rem0 with
            | none => none
            | some (bindings, rem1) =>
                match decodeExprFuel fuel rem1 with
                | none => none
                | some (body, rem2) => some (.letRecNode bindings body, rem2)
      else if tag = 30 then
        match rest with
        | [] => none
        | count :: rem0 =>
            match decodeExprListAux (decodeExprFuel fuel) count rem0 with
            | none => none
            | some (fields, rem1) => some (.recordMakeNode fields, rem1)
      else if tag = 33 then
        match rest with
        | [] => none
        | count :: rem0 =>
            match decodeExprListAux (decodeExprFuel fuel) count rem0 with
            | none => none
            | some (args, rem1) => some (.hostCallNode args, rem1)
      else
        none

/-- Exhausting the depth budget (`fuel = 0`, corresponding to depth `4097`) always rejects. -/
theorem decodeExprFuel_zero_rejects (tokens : List Nat) :
    decodeExprFuel 0 tokens = none := by
  cases tokens <;> rfl

/-- Any expression accepted by `decodeExprFuel fuel` has nesting depth at most `fuel`. -/
theorem decodeExprFuel_depth_le (fuel : Nat) (tokens : List Nat) (node : ExprNode) (rem : List Nat)
    (h : decodeExprFuel fuel tokens = some (node, rem)) :
    node.depth ≤ fuel := by
  induction fuel generalizing tokens node rem with
  | zero =>
      simp [decodeExprFuel] at h
  | succ k ih =>
      cases tokens with
      | nil => simp [decodeExprFuel] at h
      | cons tag rest =>
          unfold decodeExprFuel at h
          by_cases hleaf : tag ≤ 5 ∨ tag = 23 ∨ tag = 24 ∨ tag = 26
          · simp only [hleaf, ↓reduceIte, Option.some.injEq, Prod.mk.injEq] at h
            rcases h with ⟨rfl, _⟩
            simp [ExprNode.depth]
            omega
          · simp only [hleaf, ↓reduceIte] at h
            by_cases hunary : tag = 8 ∨ tag = 21 ∨ tag = 22 ∨ tag = 28 ∨ tag = 31
            · simp only [hunary, ↓reduceIte] at h
              cases h1 : decodeExprFuel k rest with
              | none => simp [h1] at h
              | some res =>
                  rcases res with ⟨inner, r1⟩
                  simp only [h1, Option.some.injEq, Prod.mk.injEq] at h
                  rcases h with ⟨rfl, _⟩
                  have hd := ih rest inner r1 h1
                  simp only [ExprNode.depth]
                  omega
            · simp only [hunary, ↓reduceIte] at h
              by_cases hbin : tag = 6 ∨ tag = 7 ∨ tag = 9 ∨ tag = 18 ∨ tag = 27 ∨ tag = 29 ∨ tag = 32
              · simp only [hbin, ↓reduceIte] at h
                cases h1 : decodeExprFuel k rest with
                | none => simp [h1] at h
                | some res1 =>
                    rcases res1 with ⟨lhs, r1⟩
                    simp only [h1] at h
                    cases h2 : decodeExprFuel k r1 with
                    | none => simp [h2] at h
                    | some res2 =>
                        rcases res2 with ⟨rhs, r2⟩
                        simp only [h2, Option.some.injEq, Prod.mk.injEq] at h
                        rcases h with ⟨rfl, _⟩
                        have hd1 := ih rest lhs r1 h1
                        have hd2 := ih r1 rhs r2 h2
                        simp only [ExprNode.depth]
                        omega
              · simp only [hbin, ↓reduceIte] at h
                by_cases hif : tag = 14
                · simp only [hif, ↓reduceIte] at h
                  cases h1 : decodeExprFuel k rest with
                  | none => simp [h1] at h
                  | some res1 =>
                      rcases res1 with ⟨a, r1⟩
                      simp only [h1] at h
                      cases h2 : decodeExprFuel k r1 with
                      | none => simp [h2] at h
                      | some res2 =>
                          rcases res2 with ⟨b, r2⟩
                          simp only [h2] at h
                          cases h3 : decodeExprFuel k r2 with
                          | none => simp [h3] at h
                          | some res3 =>
                              rcases res3 with ⟨c, r3⟩
                              simp only [h3, Option.some.injEq, Prod.mk.injEq] at h
                              rcases h with ⟨rfl, _⟩
                              have hd1 := ih rest a r1 h1
                              have hd2 := ih r1 b r2 h2
                              have hd3 := ih r2 c r3 h3
                              simp only [ExprNode.depth]
                              omega
                · simp only [hif, ↓reduceIte] at h
                  by_cases hclo : tag = 17
                  · simp only [hclo, ↓reduceIte] at h
                    cases h1 : decodeExprFuel k rest with
                    | none => simp [h1] at h
                    | some res =>
                        rcases res with ⟨cap, r1⟩
                        simp only [h1, Option.some.injEq, Prod.mk.injEq] at h
                        rcases h with ⟨rfl, _⟩
                        have hd := ih rest cap r1 h1
                        simp only [ExprNode.depth]
                        omega
                  · simp only [hclo, ↓reduceIte] at h
                    by_cases hperf : tag = 19
                    · simp only [hperf, ↓reduceIte] at h
                      cases h1 : decodeExprFuel k rest with
                      | none => simp [h1] at h
                      | some res =>
                          rcases res with ⟨arg, r1⟩
                          simp only [h1, Option.some.injEq, Prod.mk.injEq] at h
                          rcases h with ⟨rfl, _⟩
                          have hd := ih rest arg r1 h1
                          simp only [ExprNode.depth]
                          omega
                    · simp only [hperf, ↓reduceIte] at h
                      by_cases hhan : tag = 20
                      · simp only [hhan, ↓reduceIte] at h
                        cases h1 : decodeExprFuel k rest with
                        | none => simp [h1] at h
                        | some res1 =>
                            rcases res1 with ⟨body, r1⟩
                            simp only [h1] at h
                            cases h2 : decodeExprFuel k r1 with
                            | none => simp [h2] at h
                            | some res2 =>
                                rcases res2 with ⟨hn, r2⟩
                                simp only [h2] at h
                                cases h3 : decodeExprFuel k r2 with
                                | none => simp [h3] at h
                                | some res3 =>
                                    rcases res3 with ⟨rt, r3⟩
                                    simp only [h3, Option.some.injEq, Prod.mk.injEq] at h
                                    rcases h with ⟨rfl, _⟩
                                    have hd1 := ih rest body r1 h1
                                    have hd2 := ih r1 hn r2 h2
                                    have hd3 := ih r2 rt r3 h3
                                    simp only [ExprNode.depth]
                                    omega
                      · simp only [hhan, ↓reduceIte] at h
                        by_cases hletrec : tag = 25
                        · simp only [hletrec, ↓reduceIte] at h
                          cases rest with
                          | nil => simp at h
                          | cons count rem0 =>
                              cases h1 : decodeExprListAux (decodeExprFuel k) count rem0 with
                              | none => simp [h1] at h
                              | some res1 =>
                                  rcases res1 with ⟨bindings, r1⟩
                                  simp only [h1] at h
                                  cases h2 : decodeExprFuel k r1 with
                                  | none => simp [h2] at h
                                  | some res2 =>
                                      rcases res2 with ⟨body, r2⟩
                                      simp only [h2, Option.some.injEq, Prod.mk.injEq] at h
                                      rcases h with ⟨rfl, _⟩
                                      have hd1 := decodeExprListAux_depth_le (decodeExprFuel k) k
                                        (fun ts x r hx => ih ts x r hx) count rem0 bindings r1 h1
                                      have hd2 := ih r1 body r2 h2
                                      simp only [ExprNode.depth]
                                      omega
                        · simp only [hletrec, ↓reduceIte] at h
                          by_cases hrec : tag = 30
                          · simp only [hrec, ↓reduceIte] at h
                            cases rest with
                            | nil => simp at h
                            | cons count rem0 =>
                                cases h1 : decodeExprListAux (decodeExprFuel k) count rem0 with
                                | none => simp [h1] at h
                                | some res1 =>
                                    rcases res1 with ⟨fields, r1⟩
                                    simp only [h1, Option.some.injEq, Prod.mk.injEq] at h
                                    rcases h with ⟨rfl, _⟩
                                    have hd1 := decodeExprListAux_depth_le (decodeExprFuel k) k
                                      (fun ts x r hx => ih ts x r hx) count rem0 fields r1 h1
                                    simp only [ExprNode.depth]
                                    omega
                          · simp only [hrec, ↓reduceIte] at h
                            by_cases hhost : tag = 33
                            · simp only [hhost, ↓reduceIte] at h
                              cases rest with
                              | nil => simp at h
                              | cons count rem0 =>
                                  cases h1 : decodeExprListAux (decodeExprFuel k) count rem0 with
                                  | none => simp [h1] at h
                                  | some res1 =>
                                      rcases res1 with ⟨args, r1⟩
                                      simp only [h1, Option.some.injEq, Prod.mk.injEq] at h
                                      rcases h with ⟨rfl, _⟩
                                      have hd1 := decodeExprListAux_depth_le (decodeExprFuel k) k
                                        (fun ts x r hx => ih ts x r hx) count rem0 args r1 h1
                                      simp only [ExprNode.depth]
                                      omega
                            · simp [hhost] at h

/-- Under initial budget `maxExprDepth = 4096`, decoding terminates and bounds depth by `4096`. -/
theorem mcoreIr_depth_4096_bounded (tokens : List Nat) (node : ExprNode) (rem : List Nat)
    (h : decodeExprFuel maxExprDepth tokens = some (node, rem)) :
    node.depth ≤ 4096 :=
  decodeExprFuel_depth_le maxExprDepth tokens node rem h

-- ============================================================================
-- 4. Algebraic Effect Handler Classification Completeness and Uniqueness (ADR 0017)
-- ============================================================================

/-- Handler continuation classification matching `src/effects.rs::HandlerKind`. -/
inductive HandlerKind where
  | tailResumptive
  | abortive
  | generalCont
  deriving DecidableEq, Repr

/-- Maps `HandlerKind` to its `MCOR` v1 wire tag (`0`, `1`, `2`). -/
def handlerKindToTag : HandlerKind → Nat
  | .tailResumptive => 0
  | .abortive => 1
  | .generalCont => 2

/-- Decodes a `MCOR` v1 `HandlerKind` wire tag. -/
def tagToHandlerKind : Nat → Option HandlerKind
  | 0 => some .tailResumptive
  | 1 => some .abortive
  | 2 => some .generalCont
  | _ => none

/-- Wire tag roundtrip for `HandlerKind`. -/
theorem handlerKind_tag_roundtrip (k : HandlerKind) :
    tagToHandlerKind (handlerKindToTag k) = some k := by
  cases k <;> rfl

/-- Abstract handler clause body AST modeling `resume` occurrence and tail position. -/
inductive ClauseExpr where
  | pureLeaf
  | resumeBare
  | resumeApp (arg : ClauseExpr)
  | nonTailWrap (inner : ClauseExpr)
  | branch (cond thenBr elseBr : ClauseExpr)
  deriving DecidableEq, Repr

/-- Models `src/effects.rs::expr_mentions_resume`. -/
def mentionsResume : ClauseExpr → Bool
  | .pureLeaf => false
  | .resumeBare => true
  | .resumeApp _ => true
  | .nonTailWrap inner => mentionsResume inner
  | .branch cond t e => mentionsResume cond || mentionsResume t || mentionsResume e

/-- Models `src/effects.rs::is_tail_resumptive_expr`. -/
def isTailResumptive : ClauseExpr → Bool
  | .resumeApp arg => !mentionsResume arg
  | .branch cond t e =>
      !mentionsResume cond &&
      (!mentionsResume t || isTailResumptive t) &&
      (!mentionsResume e || isTailResumptive e) &&
      (mentionsResume t || mentionsResume e)
  | _ => false

/-- Models `src/effects.rs::classify_handler_clause`. -/
def classifyHandlerClause (e : ClauseExpr) : HandlerKind :=
  if !mentionsResume e then
    .abortive
  else if isTailResumptive e then
    .tailResumptive
  else
    .generalCont

/-- Every handler clause body is classified into one of the three `HandlerKind` variants. -/
theorem handlerKind_exhaustive (e : ClauseExpr) :
    classifyHandlerClause e = .tailResumptive ∨
      classifyHandlerClause e = .abortive ∨
      classifyHandlerClause e = .generalCont := by
  unfold classifyHandlerClause
  cases mentionsResume e <;> cases isTailResumptive e <;> simp

/-- Classification of any handler clause body is unique and mutually exclusive. -/
theorem handlerKind_unique (e : ClauseExpr) :
    (classifyHandlerClause e = .abortive ↔ mentionsResume e = false) ∧
    (classifyHandlerClause e = .tailResumptive ↔ mentionsResume e = true ∧ isTailResumptive e = true) ∧
    (classifyHandlerClause e = .generalCont ↔ mentionsResume e = true ∧ isTailResumptive e = false) := by
  unfold classifyHandlerClause
  cases mentionsResume e <;> cases isTailResumptive e <;> simp

-- ============================================================================
-- 5. MCOR v2 Header Flags, Tags, 65536-Word BigInt Bound, and v2 Extensions (ADR 0025, ADR 0027)
-- ============================================================================

/-- Maximum 64-bit limbs allowed in `FrontendExpr::BigIntLit` (`src/compiler/mcore_ir.rs::MAX_EXACT_INT_WORDS`). -/
def maxExactIntWords : Nat := 65536

/-- Known v2 flag mask (`0x00FF = 255`). -/
def v2KnownFlagsMask : Nat := 255

/-- Models `parse_frontend_core_binary` header `(schema_version, flags)` validation. -/
def validHeaderFlags (ver flags : Nat) : Bool :=
  (ver == 1 && flags == 0) || (ver == 2 && flags ≤ v2KnownFlagsMask)

theorem v1_flags_must_be_zero (flags : Nat) :
    validHeaderFlags 1 flags = true → flags = 0 := by
  intro h
  simp [validHeaderFlags] at h
  exact h

theorem v2_flags_within_known_mask (flags : Nat) :
    validHeaderFlags 2 flags = true → flags ≤ 255 := by
  intro h
  simp [validHeaderFlags, v2KnownFlagsMask] at h
  exact h

theorem invalid_v2_flags_rejected (flags : Nat) (hgt : 255 < flags) :
    validHeaderFlags 2 flags = false := by
  simp [validHeaderFlags, v2KnownFlagsMask]
  omega

/-- Models `HostCall` (tag `33`) header guard: `version >= 2 && (flags & 0x0080) != 0`. -/
def validHostCallFlag (ver flags : Nat) : Bool :=
  (ver == 2) && ((flags / 128) % 2 == 1)

theorem hostCall_requires_v2_and_flag (ver flags : Nat) :
    validHostCallFlag ver flags = true → ver = 2 ∧ (flags / 128) % 2 = 1 := by
  intro h
  simp [validHostCallFlag] at h
  exact h

theorem v1_rejects_hostCall_flag (flags : Nat) :
    validHostCallFlag 1 flags = false := by
  simp [validHostCallFlag]

theorem unassigned_tags_above_33_rejected (fuel tag : Nat) (rest : List Nat)
    (htag : 33 < tag) :
    decodeExprFuel fuel (tag :: rest) = none := by
  cases fuel with
  | zero => rfl
  | succ k =>
      unfold decodeExprFuel
      repeat rw [if_neg (by omega)]

theorem recordMake_zero_fields_decode (fuel : Nat) (rest : List Nat) :
    decodeExprFuel (fuel + 1) (30 :: 0 :: rest) = some (.recordMakeNode [], rest) := by
  simp [decodeExprFuel, decodeExprListAux]

theorem hostCall_zero_args_decode (fuel : Nat) (rest : List Nat) :
    decodeExprFuel (fuel + 1) (33 :: 0 :: rest) = some (.hostCallNode [], rest) := by
  simp [decodeExprFuel, decodeExprListAux]

theorem unsupported_schema_version_rejected (ver flags : Nat) (hne1 : ver ≠ 1) (hne2 : ver ≠ 2) :
    validHeaderFlags ver flags = false := by
  have hv1 : (ver == 1) = false := beq_false_of_ne hne1
  have hv2 : (ver == 2) = false := beq_false_of_ne hne2
  simp [validHeaderFlags, hv1, hv2]

/-- Models `decode_val_type` tag validation (`v1`: `0..=3`, `v2`: `0..=8`). -/
def validValTypeTag (ver tag : Nat) : Bool :=
  (ver == 1 && tag ≤ 3) || (ver == 2 && tag ≤ 8)

theorem v1_valTypeTag_bounded (tag : Nat) (h : validValTypeTag 1 tag = true) : tag ≤ 3 := by
  simp [validValTypeTag] at h
  exact h

theorem v2_valTypeTag_bounded (tag : Nat) (h : validValTypeTag 2 tag = true) : tag ≤ 8 := by
  simp [validValTypeTag] at h
  exact h

theorem invalid_v1_valTypeTag_rejected (tag : Nat) (h : 3 < tag) :
    validValTypeTag 1 tag = false := by
  simp [validValTypeTag]
  omega

theorem invalid_v2_valTypeTag_rejected (tag : Nat) (h : 8 < tag) :
    validValTypeTag 2 tag = false := by
  simp [validValTypeTag]
  omega

theorem v2_valTypeTag_8_valid : validValTypeTag 2 8 = true := by
  decide

theorem v2_valTypeTag_9_rejected : validValTypeTag 2 9 = false := by
  decide

/-- Models `decode_prim_op` tag validation (`v1`: `0..=13`, `v2`: `0..=65`). -/
def validPrimOpTag (ver tag : Nat) : Bool :=
  (ver == 1 && tag ≤ 13) || (ver == 2 && tag ≤ 65)

theorem v1_primOpTag_bounded (tag : Nat) (h : validPrimOpTag 1 tag = true) : tag ≤ 13 := by
  simp [validPrimOpTag] at h
  exact h

theorem v2_primOpTag_bounded (tag : Nat) (h : validPrimOpTag 2 tag = true) : tag ≤ 65 := by
  simp [validPrimOpTag] at h
  exact h

theorem invalid_v1_primOpTag_rejected (tag : Nat) (h : 13 < tag) :
    validPrimOpTag 1 tag = false := by
  simp [validPrimOpTag]
  omega

theorem invalid_v2_primOpTag_rejected (tag : Nat) (h : 65 < tag) :
    validPrimOpTag 2 tag = false := by
  simp [validPrimOpTag]
  omega

/-- Models `decode_inline_hint` tag validation (`0..=3`: `None`, `Inlinable`, `Always`, `Never`). -/
def validInlineHintTag (tag : Nat) : Bool :=
  decide (tag ≤ 3)

theorem inlineHintTag_bounded (tag : Nat) (h : validInlineHintTag tag = true) : tag ≤ 3 := by
  simp [validInlineHintTag] at h
  exact h

theorem invalid_inlineHintTag_rejected (tag : Nat) (h : 3 < tag) :
    validInlineHintTag tag = false := by
  simp [validInlineHintTag]
  omega

/-- Models `BigIntLit` limb count bound `words.len() ≤ MAX_EXACT_INT_WORDS`. -/
def validBigIntWords (wlen : Nat) : Bool :=
  decide (wlen ≤ maxExactIntWords)

theorem bigIntWords_bounded (wlen : Nat) (h : validBigIntWords wlen = true) :
    wlen ≤ 65536 := by
  simp [validBigIntWords, maxExactIntWords] at h
  exact h

theorem bigIntWords_overflow_rejected (wlen : Nat) (h : 65537 ≤ wlen) :
    validBigIntWords wlen = false := by
  simp [validBigIntWords, maxExactIntWords]
  omega

/-- v2 tags `23` (`HostOpaqueLit`), `24` (`BigIntLit`), and `26` (`FloatLit`) decode as leaves when `fuel > 0`. -/
theorem mcoreIrV2_leaf_tags_depth_one (fuel tag : Nat) (rest : List Nat)
    (hleaf : tag = 23 ∨ tag = 24 ∨ tag = 26) :
    decodeExprFuel (fuel + 1) (tag :: rest) = some (.leaf tag, rest) := by
  unfold decodeExprFuel
  rcases hleaf with rfl | rfl | rfl <;> simp

end Emet.McoreIr
