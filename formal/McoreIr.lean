/-
  Formal model for Emet's binary `mcore-ir v1` (`MCOR`) wire encoding and depth bounds (ADR 0016).
  Traces directly to `src/compiler/mcore_ir.rs`:
  - `zigzag_encode` / `zigzag_decode` (`zigzagEncode`, `zigzagDecode`, `zigzag_roundtrip`)
  - `encode_uleb128` / `read_uleb128` (`uleb128Encode`, `uleb128Decode`, `uleb128_roundtrip`)
  - `MCORE_MAX_EXPR_DEPTH = 4096` and bounded expression decoding (`maxExprDepth`, `decodeExprFuel`)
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

/-- Core expression shape modeling leaf, unary, and binary expression constructors. -/
inductive ExprNode where
  | leaf (tag : Nat)
  | unary (tag : Nat) (inner : ExprNode)
  | binary (tag : Nat) (lhs rhs : ExprNode)
  deriving DecidableEq, Repr

/-- Nesting depth of a decoded `ExprNode`. -/
def ExprNode.depth : ExprNode → Nat
  | .leaf _ => 1
  | .unary _ inner => 1 + inner.depth
  | .binary _ lhs rhs => 1 + max lhs.depth rhs.depth

/--
  Fuel-bounded expression decoder matching the iterative stack decoder's depth bound:
  each recursion decrements remaining depth `fuel` by 1 (`fuel + 1 → fuel`), and `fuel = 0`
  immediately rejects with `none`, guaranteeing termination on arbitrary byte streams.
-/
def decodeExprFuel : Nat → List Nat → Option (ExprNode × List Nat)
  | 0, _ => none
  | _, [] => none
  | fuel + 1, tag :: rest =>
      if tag ≤ 5 then
        some (.leaf tag, rest)
      else if tag = 8 ∨ tag = 21 then
        match decodeExprFuel fuel rest with
        | none => none
        | some (inner, rem) => some (.unary tag inner, rem)
      else if tag = 6 ∨ tag = 7 ∨ tag = 9 then
        match decodeExprFuel fuel rest with
        | none => none
        | some (lhs, rem1) =>
            match decodeExprFuel fuel rem1 with
            | none => none
            | some (rhs, rem2) => some (.binary tag lhs rhs, rem2)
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
          by_cases hleaf : tag ≤ 5
          · simp only [hleaf, ↓reduceIte, Option.some.injEq, Prod.mk.injEq] at h
            rcases h with ⟨rfl, _⟩
            simp [ExprNode.depth]
            omega
          · simp only [hleaf, ↓reduceIte] at h
            by_cases hunary : tag = 8 ∨ tag = 21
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
              by_cases hbin : tag = 6 ∨ tag = 7 ∨ tag = 9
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
              · simp [hbin] at h

/-- Under initial budget `maxExprDepth = 4096`, decoding terminates and bounds depth by `4096`. -/
theorem mcoreIr_depth_4096_bounded (tokens : List Nat) (node : ExprNode) (rem : List Nat)
    (h : decodeExprFuel maxExprDepth tokens = some (node, rem)) :
    node.depth ≤ 4096 :=
  decodeExprFuel_depth_le maxExprDepth tokens node rem h

end Emet.McoreIr
