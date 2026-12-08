/-
  Formal verification model for constant-time cryptographic primitives and canonical DER integer
  encoding in `src/runtime/crypto.rs` (ADR 0012).
  Covers:
  1. Constant-time bitmask selection (`ctSelectWord`, `ctMaskXorWord`) and GF(2^128) step equivalence.
  2. Exhaustive 256-input equivalence between the Boyar-Peralta bitsliced AES S-box
     (`aesSboxBitslice`) and the NIST FIPS 197 reference lookup table.
  3. Uniqueness (injectivity) of canonical DER unsigned integer encoding (`parse_der_uint`).
-/

namespace Emet.Crypto

-- ============================================================================
-- 1. Constant-time bitmask selection & GF(2^128) step equivalence
-- ============================================================================

def ctSelectBit (whenFalse whenTrue cond : Bool) : Bool :=
  xor whenFalse (cond && (xor whenFalse whenTrue))

theorem ctSelectBit_false (a b : Bool) : ctSelectBit a b false = a := by
  cases a <;> cases b <;> rfl

theorem ctSelectBit_true (a b : Bool) : ctSelectBit a b true = b := by
  cases a <;> cases b <;> rfl

def ctMaskXorBit (acc val cond : Bool) : Bool :=
  xor acc (cond && val)

theorem ctMaskXorBit_eq (acc val cond : Bool) :
    ctMaskXorBit acc val cond = if cond then xor acc val else acc := by
  cases acc <;> cases val <;> cases cond <;> rfl

def ctSelectWord : List Bool → List Bool → Bool → List Bool
  | [], _, _ => []
  | _, [], _ => []
  | a :: as, b :: bs, cond => ctSelectBit a b cond :: ctSelectWord as bs cond

theorem ctSelectWord_false (a b : List Bool) (h : a.length = b.length) :
    ctSelectWord a b false = a := by
  induction a generalizing b with
  | nil => cases b <;> rfl
  | cons x xs ih =>
      cases b with
      | nil => simp at h
      | cons y ys =>
          simp only [List.length_cons, Nat.succ.injEq] at h
          simp [ctSelectWord, ctSelectBit_false, ih ys h]

theorem ctSelectWord_true (a b : List Bool) (h : a.length = b.length) :
    ctSelectWord a b true = b := by
  induction a generalizing b with
  | nil =>
      cases b with
      | nil => rfl
      | cons _ _ => simp at h
  | cons x xs ih =>
      cases b with
      | nil => simp at h
      | cons y ys =>
          simp only [List.length_cons, Nat.succ.injEq] at h
          simp [ctSelectWord, ctSelectBit_true, ih ys h]

def ctMaskXorWord : List Bool → List Bool → Bool → List Bool
  | [], _, _ => []
  | _, [], _ => []
  | a :: as, b :: bs, cond => ctMaskXorBit a b cond :: ctMaskXorWord as bs cond

def wordXor : List Bool → List Bool → List Bool
  | [], _ => []
  | _, [] => []
  | a :: as, b :: bs => xor a b :: wordXor as bs

theorem ctMaskXorWord_eq (a b : List Bool) (cond : Bool) (h : a.length = b.length) :
    ctMaskXorWord a b cond = if cond then wordXor a b else a := by
  cases cond
  · induction a generalizing b with
    | nil => cases b <;> rfl
    | cons x xs ih =>
        cases b with
        | nil => simp at h
        | cons y ys =>
            simp only [List.length_cons, Nat.succ.injEq] at h
            simp [ctMaskXorWord, ctMaskXorBit, ih ys h]
  · induction a generalizing b with
    | nil => cases b <;> rfl
    | cons x xs ih =>
        cases b with
        | nil => simp at h
        | cons y ys =>
            simp only [List.length_cons, Nat.succ.injEq] at h
            simp [ctMaskXorWord, wordXor, ctMaskXorBit, ih ys h]

/-- Algebraic equivalence of masked `gf128_mul` step vs conditional branching step. -/
def gf128StepBranch (xBit : Bool) (z v vShifted poly : List Bool) (lsb : Bool) :
    List Bool × List Bool :=
  let z' := if xBit then wordXor z v else z
  let v' := if lsb then wordXor vShifted poly else vShifted
  (z', v')

def gf128StepMasked (xBit : Bool) (z v vShifted poly : List Bool) (lsb : Bool) :
    List Bool × List Bool :=
  let z' := ctMaskXorWord z v xBit
  let v' := ctMaskXorWord vShifted poly lsb
  (z', v')

theorem gf128StepMasked_eq_branch (xBit : Bool) (z v vShifted poly : List Bool) (lsb : Bool)
    (hzv : z.length = v.length) (hvp : vShifted.length = poly.length) :
    gf128StepMasked xBit z v vShifted poly lsb =
      gf128StepBranch xBit z v vShifted poly lsb := by
  simp [gf128StepMasked, gf128StepBranch, ctMaskXorWord_eq z v xBit hzv,
    ctMaskXorWord_eq vShifted poly lsb hvp]

-- ============================================================================
-- 2. Bitsliced AES S-box exhaustive equivalence across all 256 inputs
-- ============================================================================

def aesSboxRow0  : List UInt8 := [0x63,0x7c,0x77,0x7b,0xf2,0x6b,0x6f,0xc5,0x30,0x01,0x67,0x2b,0xfe,0xd7,0xab,0x76]
def aesSboxRow1  : List UInt8 := [0xca,0x82,0xc9,0x7d,0xfa,0x59,0x47,0xf0,0xad,0xd4,0xa2,0xaf,0x9c,0xa4,0x72,0xc0]
def aesSboxRow2  : List UInt8 := [0xb7,0xfd,0x93,0x26,0x36,0x3f,0xf7,0xcc,0x34,0xa5,0xe5,0xf1,0x71,0xd8,0x31,0x15]
def aesSboxRow3  : List UInt8 := [0x04,0xc7,0x23,0xc3,0x18,0x96,0x05,0x9a,0x07,0x12,0x80,0xe2,0xeb,0x27,0xb2,0x75]
def aesSboxRow4  : List UInt8 := [0x09,0x83,0x2c,0x1a,0x1b,0x6e,0x5a,0xa0,0x52,0x3b,0xd6,0xb3,0x29,0xe3,0x2f,0x84]
def aesSboxRow5  : List UInt8 := [0x53,0xd1,0x00,0xed,0x20,0xfc,0xb1,0x5b,0x6a,0xcb,0xbe,0x39,0x4a,0x4c,0x58,0xcf]
def aesSboxRow6  : List UInt8 := [0xd0,0xef,0xaa,0xfb,0x43,0x4d,0x33,0x85,0x45,0xf9,0x02,0x7f,0x50,0x3c,0x9f,0xa8]
def aesSboxRow7  : List UInt8 := [0x51,0xa3,0x40,0x8f,0x92,0x9d,0x38,0xf5,0xbc,0xb6,0xda,0x21,0x10,0xff,0xf3,0xd2]
def aesSboxRow8  : List UInt8 := [0xcd,0x0c,0x13,0xec,0x5f,0x97,0x44,0x17,0xc4,0xa7,0x7e,0x3d,0x64,0x5d,0x19,0x73]
def aesSboxRow9  : List UInt8 := [0x60,0x81,0x4f,0xdc,0x22,0x2a,0x90,0x88,0x46,0xee,0xb8,0x14,0xde,0x5e,0x0b,0xdb]
def aesSboxRow10 : List UInt8 := [0xe0,0x32,0x3a,0x0a,0x49,0x06,0x24,0x5c,0xc2,0xd3,0xac,0x62,0x91,0x95,0xe4,0x79]
def aesSboxRow11 : List UInt8 := [0xe7,0xc8,0x37,0x6d,0x8d,0xd5,0x4e,0xa9,0x6c,0x56,0xf4,0xea,0x65,0x7a,0xae,0x08]
def aesSboxRow12 : List UInt8 := [0xba,0x78,0x25,0x2e,0x1c,0xa6,0xb4,0xc6,0xe8,0xdd,0x74,0x1f,0x4b,0xbd,0x8b,0x8a]
def aesSboxRow13 : List UInt8 := [0x70,0x3e,0xb5,0x66,0x48,0x03,0xf6,0x0e,0x61,0x35,0x57,0xb9,0x86,0xc1,0x1d,0x9e]
def aesSboxRow14 : List UInt8 := [0xe1,0xf8,0x98,0x11,0x69,0xd9,0x8e,0x94,0x9b,0x1e,0x87,0xe9,0xce,0x55,0x28,0xdf]
def aesSboxRow15 : List UInt8 := [0x8c,0xa1,0x89,0x0d,0xbf,0xe6,0x42,0x68,0x41,0x99,0x2d,0x0f,0xb0,0x54,0xbb,0x16]

def aesSboxTable : List UInt8 :=
  aesSboxRow0 ++ (aesSboxRow1 ++ (aesSboxRow2 ++ (aesSboxRow3 ++
  (aesSboxRow4 ++ (aesSboxRow5 ++ (aesSboxRow6 ++ (aesSboxRow7 ++
  (aesSboxRow8 ++ (aesSboxRow9 ++ (aesSboxRow10 ++ (aesSboxRow11 ++
  (aesSboxRow12 ++ (aesSboxRow13 ++ (aesSboxRow14 ++ aesSboxRow15))))))))))))))

def aesSboxTableLookup (b : UInt8) : UInt8 :=
  aesSboxTable.getD b.toNat 0

def aesSboxBits (x0 x1 x2 x3 x4 x5 x6 x7 : Bool) : UInt8 :=
  let y14 := xor x3 x5
  let y13 := xor x0 x6
  let y9 := xor x0 x3
  let y8 := xor x0 x5
  let t0 := xor x1 x2
  let y1 := xor t0 x7
  let y4 := xor y1 x3
  let y12 := xor y13 y14
  let y2 := xor y1 x0
  let y5 := xor y1 x6
  let y3 := xor y5 y8
  let t1 := xor x4 y12
  let y15 := xor t1 x5
  let y20 := xor t1 x1
  let y6 := xor y15 x7
  let y10 := xor y15 t0
  let y11 := xor y20 y9
  let y7 := xor x7 y11
  let y17 := xor y10 y11
  let y19 := xor y10 y8
  let y16 := xor t0 y11
  let y21 := xor y13 y16
  let y18 := xor x0 y16

  let t2 := y12 && y15
  let t3 := y3 && y6
  let t4 := xor t3 t2
  let t5 := y4 && x7
  let t6 := xor t5 t2
  let t7 := y13 && y16
  let t8 := y5 && y1
  let t9 := xor t8 t7
  let t10 := y2 && y7
  let t11 := xor t10 t7
  let t12 := y9 && y11
  let t13 := y14 && y17
  let t14 := xor t13 t12
  let t15 := y8 && y10
  let t16 := xor t15 t12
  let t17 := xor t4 t14
  let t18 := xor t6 t16
  let t19 := xor t9 t14
  let t20 := xor t11 t16
  let t21 := xor t17 y20
  let t22 := xor t18 y19
  let t23 := xor t19 y21
  let t24 := xor t20 y18
  let t25 := xor t21 t22
  let t26 := t21 && t23
  let t27 := xor t24 t26
  let t28 := t25 && t27
  let t29 := xor t28 t22
  let t30 := xor t23 t24
  let t31 := xor t22 t26
  let t32 := t31 && t30
  let t33 := xor t32 t24
  let t34 := xor t23 t33
  let t35 := xor t27 t33
  let t36 := t24 && t35
  let t37 := xor t36 t34
  let t38 := xor t27 t36
  let t39 := t29 && t38
  let t40 := xor t25 t39
  let t41 := xor t40 t37
  let t42 := xor t29 t33
  let t43 := xor t29 t40
  let t44 := xor t33 t37
  let t45 := xor t42 t41
  let z0 := t44 && y15
  let z1 := t37 && y6
  let z2 := t33 && x7
  let z3 := t43 && y16
  let z4 := t40 && y1
  let z5 := t29 && y7
  let z6 := t42 && y11
  let z7 := t45 && y17
  let z8 := t41 && y10
  let z9 := t44 && y12
  let z10 := t37 && y3
  let z11 := t33 && y4
  let z12 := t43 && y13
  let z13 := t40 && y5
  let z14 := t29 && y2
  let z15 := t42 && y9
  let z16 := t45 && y14
  let z17 := t41 && y8

  let t46 := xor z15 z16
  let t47 := xor z10 z11
  let t48 := xor z5 z13
  let t49 := xor z9 z10
  let t50 := xor z2 z12
  let t51 := xor z2 z5
  let t52 := xor z7 z8
  let t53 := xor z0 z3
  let t54 := xor z6 z7
  let t55 := xor z16 z17
  let t56 := xor z12 t48
  let t57 := xor t50 t53
  let t58 := xor z4 t46
  let t59 := xor z3 t54
  let t60 := xor t46 t57
  let t61 := xor z14 t57
  let t62 := xor t52 t58
  let t63 := xor t49 t58
  let t64 := xor z4 t59
  let t65 := xor t61 t62
  let t66 := xor z1 t63
  let s0 := xor t59 t63
  let s6 := !(xor t56 t62)
  let s7 := !(xor t48 t60)
  let t67 := xor t64 t65
  let s3 := xor t53 t66
  let s4 := xor t51 t66
  let s5 := xor t47 t65
  let s1 := !(xor t64 s3)
  let s2 := !(xor t55 t67)

  let bit (b : Bool) (w : Nat) : Nat := if b then w else 0
  UInt8.ofNat (bit s0 128 + bit s1 64 + bit s2 32 + bit s3 16 +
    bit s4 8 + bit s5 4 + bit s6 2 + bit s7 1)

def aesSboxBitslice (input : UInt8) : UInt8 :=
  let n := input.toNat
  aesSboxBits
    ((n / 128) % 2 == 1)
    ((n / 64) % 2 == 1)
    ((n / 32) % 2 == 1)
    ((n / 16) % 2 == 1)
    ((n / 8) % 2 == 1)
    ((n / 4) % 2 == 1)
    ((n / 2) % 2 == 1)
    (n % 2 == 1)

def checkSboxRow : Nat → List UInt8 → Bool
  | _, [] => true
  | i, expected :: rest =>
      (aesSboxBitslice (UInt8.ofNat i) == expected) && checkSboxRow (i + 1) rest

theorem checkRow0  : checkSboxRow 0   aesSboxRow0  = true := by decide
theorem checkRow1  : checkSboxRow 16  aesSboxRow1  = true := by decide
theorem checkRow2  : checkSboxRow 32  aesSboxRow2  = true := by decide
theorem checkRow3  : checkSboxRow 48  aesSboxRow3  = true := by decide
theorem checkRow4  : checkSboxRow 64  aesSboxRow4  = true := by decide
theorem checkRow5  : checkSboxRow 80  aesSboxRow5  = true := by decide
theorem checkRow6  : checkSboxRow 96  aesSboxRow6  = true := by decide
theorem checkRow7  : checkSboxRow 112 aesSboxRow7  = true := by decide
theorem checkRow8  : checkSboxRow 128 aesSboxRow8  = true := by decide
theorem checkRow9  : checkSboxRow 144 aesSboxRow9  = true := by decide
theorem checkRow10 : checkSboxRow 160 aesSboxRow10 = true := by decide
theorem checkRow11 : checkSboxRow 176 aesSboxRow11 = true := by decide
theorem checkRow12 : checkSboxRow 192 aesSboxRow12 = true := by decide
theorem checkRow13 : checkSboxRow 208 aesSboxRow13 = true := by decide
theorem checkRow14 : checkSboxRow 224 aesSboxRow14 = true := by decide
theorem checkRow15 : checkSboxRow 240 aesSboxRow15 = true := by decide

theorem checkSboxRow_cons (s : Nat) (x : UInt8) (rest : List UInt8) :
    checkSboxRow s (x :: rest) =
      ((aesSboxBitslice (UInt8.ofNat s) == x) && checkSboxRow (s + 1) rest) := rfl

theorem checkSboxRow_append16 (s : Nat) (xs ys : List UInt8)
    (hlen : xs.length = 16)
    (hx : checkSboxRow s xs = true) (hy : checkSboxRow (s + 16) ys = true) :
    checkSboxRow s (xs ++ ys) = true := by
  have helper : ∀ (start : Nat) (a b : List UInt8),
      checkSboxRow start a = true → checkSboxRow (start + a.length) b = true →
      checkSboxRow start (a ++ b) = true := by
    intro start a b ha hb
    induction a generalizing start with
    | nil => simpa using hb
    | cons x rest ih =>
        rw [List.cons_append, checkSboxRow_cons, Bool.and_eq_true]
        rw [checkSboxRow_cons, Bool.and_eq_true] at ha
        refine ⟨ha.1, ih (start + 1) ha.2 ?_⟩
        rw [List.length_cons] at hb
        have heq : start + (rest.length + 1) = start + 1 + rest.length := by omega
        rwa [← heq]
  exact helper s xs ys hx (hlen ▸ hy)

theorem checkSboxAll_true : checkSboxRow 0 aesSboxTable = true := by
  unfold aesSboxTable
  refine checkSboxRow_append16 0   _ _ rfl checkRow0  ?_
  refine checkSboxRow_append16 16  _ _ rfl checkRow1  ?_
  refine checkSboxRow_append16 32  _ _ rfl checkRow2  ?_
  refine checkSboxRow_append16 48  _ _ rfl checkRow3  ?_
  refine checkSboxRow_append16 64  _ _ rfl checkRow4  ?_
  refine checkSboxRow_append16 80  _ _ rfl checkRow5  ?_
  refine checkSboxRow_append16 96  _ _ rfl checkRow6  ?_
  refine checkSboxRow_append16 112 _ _ rfl checkRow7  ?_
  refine checkSboxRow_append16 128 _ _ rfl checkRow8  ?_
  refine checkSboxRow_append16 144 _ _ rfl checkRow9  ?_
  refine checkSboxRow_append16 160 _ _ rfl checkRow10 ?_
  refine checkSboxRow_append16 176 _ _ rfl checkRow11 ?_
  refine checkSboxRow_append16 192 _ _ rfl checkRow12 ?_
  refine checkSboxRow_append16 208 _ _ rfl checkRow13 ?_
  refine checkSboxRow_append16 224 _ _ rfl checkRow14 checkRow15

theorem checkSboxRow_sound (start : Nat) (xs : List UInt8)
    (h : checkSboxRow start xs = true) (k : Nat) (hk : k < xs.length) :
    aesSboxBitslice (UInt8.ofNat (start + k)) = xs.getD k 0 := by
  induction xs generalizing start k with
  | nil =>
      have : k < 0 := hk
      exact absurd this (Nat.not_lt_zero k)
  | cons x rest ih =>
      rw [checkSboxRow_cons, Bool.and_eq_true, beq_iff_eq] at h
      cases k with
      | zero => exact h.1
      | succ k' =>
          have hlt : k' < rest.length := Nat.lt_of_succ_lt_succ hk
          have hstep := ih (start + 1) h.2 k' hlt
          have hidx : start + (k' + 1) = start + 1 + k' := by omega
          rw [hidx]
          exact hstep

theorem aesSboxTable_length : aesSboxTable.length = 256 := by
  unfold aesSboxTable
  simp only [List.length_append]
  rfl

theorem aesSboxBitslice_eq_table :
    ∀ i : Fin 256,
      aesSboxBitslice (UInt8.ofNat i.val) = aesSboxTableLookup (UInt8.ofNat i.val) := by
  intro i
  have hlt : i.val < aesSboxTable.length := Nat.lt_of_lt_of_eq i.isLt aesSboxTable_length.symm
  have hsound := checkSboxRow_sound 0 aesSboxTable checkSboxAll_true i.val hlt
  simp only [Nat.zero_add] at hsound
  have hto : (UInt8.ofNat i.val).toNat = i.val := by
    change i.val % Nat.succ 255 = i.val
    exact Nat.mod_eq_of_lt i.isLt
  rw [aesSboxTableLookup, hto]
  exact hsound

-- ============================================================================
-- 3. Canonical DER unsigned integer encoding uniqueness (injectivity)
-- ============================================================================

/-- Mirrors `parse_der_uint` invariants on the big-endian integer payload bytes. -/
def CanonicalDerUint : List UInt8 → Prop
  | [] => False
  | [b] => b.toNat < 128
  | b0 :: b1 :: _ => b0.toNat < 128 ∧ (b0.toNat = 0 → 128 ≤ b1.toNat)

def decodeDerValueAux (acc : Nat) : List UInt8 → Nat
  | [] => acc
  | b :: bs => decodeDerValueAux (acc * 256 + b.toNat) bs

def decodeDerValue (bs : List UInt8) : Nat :=
  decodeDerValueAux 0 bs

theorem pow256_pos (n : Nat) : 0 < 256 ^ n := by
  induction n with
  | zero => decide
  | succ k ih =>
      rw [Nat.pow_succ]
      omega

theorem decodeDerValueAux_eq (acc : Nat) (bs : List UInt8) :
    decodeDerValueAux acc bs = acc * 256 ^ bs.length + decodeDerValue bs := by
  induction bs generalizing acc with
  | nil => simp [decodeDerValueAux, decodeDerValue]
  | cons b bs ih =>
      simp only [decodeDerValueAux, decodeDerValue, List.length_cons]
      rw [ih (acc * 256 + b.toNat), ih (0 * 256 + b.toNat)]
      simp only [Nat.zero_mul, Nat.zero_add, Nat.pow_succ]
      have hd : (acc * 256 + b.toNat) * 256 ^ bs.length =
          acc * (256 ^ bs.length * 256) + b.toNat * 256 ^ bs.length := by
        rw [Nat.add_mul, Nat.mul_assoc, Nat.mul_comm 256 (256 ^ bs.length)]
      omega

theorem decodeDerValue_cons (b : UInt8) (bs : List UInt8) :
    decodeDerValue (b :: bs) = b.toNat * 256 ^ bs.length + decodeDerValue bs := by
  change decodeDerValueAux (0 * 256 + b.toNat) bs = _
  rw [decodeDerValueAux_eq]
  simp

theorem decodeDerValue_lt_pow (bs : List UInt8) :
    decodeDerValue bs < 256 ^ bs.length := by
  induction bs with
  | nil => simp [decodeDerValue, decodeDerValueAux]
  | cons b bs ih =>
      rw [decodeDerValue_cons, List.length_cons, Nat.pow_succ]
      have hb : b.toNat ≤ 255 := Nat.le_pred_of_lt b.val.isLt
      have hmul : b.toNat * 256 ^ bs.length ≤ 255 * 256 ^ bs.length :=
        Nat.mul_le_mul_right _ hb
      omega

theorem decodeDerValue_same_len_inj (a b : List UInt8)
    (hlen : a.length = b.length) (hval : decodeDerValue a = decodeDerValue b) :
    a = b := by
  induction a generalizing b with
  | nil =>
      cases b with
      | nil => rfl
      | cons _ _ => simp at hlen
  | cons x xs ih =>
      cases b with
      | nil => simp at hlen
      | cons y ys =>
          simp only [List.length_cons, Nat.succ.injEq] at hlen
          rw [decodeDerValue_cons, decodeDerValue_cons, hlen] at hval
          have hx : decodeDerValue xs < 256 ^ ys.length := by
            rw [← hlen]; exact decodeDerValue_lt_pow xs
          have hy : decodeDerValue ys < 256 ^ ys.length := decodeDerValue_lt_pow ys
          have hxy : x.toNat = y.toNat := by
            apply Nat.le_antisymm
            · apply Nat.le_of_not_lt
              intro hgt
              have h1 : y.toNat + 1 ≤ x.toNat := hgt
              have h2 : (y.toNat + 1) * 256 ^ ys.length ≤ x.toNat * 256 ^ ys.length :=
                Nat.mul_le_mul_right _ h1
              rw [Nat.add_mul, Nat.one_mul] at h2
              omega
            · apply Nat.le_of_not_lt
              intro hlt
              have h1 : x.toNat + 1 ≤ y.toNat := hlt
              have h2 : (x.toNat + 1) * 256 ^ ys.length ≤ y.toNat * 256 ^ ys.length :=
                Nat.mul_le_mul_right _ h1
              rw [Nat.add_mul, Nat.one_mul] at h2
              omega
          have hrest : decodeDerValue xs = decodeDerValue ys := by
            rw [hxy] at hval
            omega
          have hxeq : x = y := by
            cases x with
            | mk xv =>
                cases y with
                | mk yv =>
                    have hfv : xv.val = yv.val := hxy
                    have hf : xv = yv := Fin.eq_of_val_eq hfv
                    rw [hf]
          rw [hxeq, ih ys hlen hrest]

theorem canonicalDerUint_lower_bound (bs : List UInt8) (hc : CanonicalDerUint bs) :
    bs.length = 1 ∨ 128 * 256 ^ (bs.length - 2) ≤ decodeDerValue bs := by
  cases bs with
  | nil => exact False.elim hc
  | cons b0 rest =>
      cases rest with
      | nil => exact Or.inl rfl
      | cons b1 tail =>
          have hzero : b0.toNat = 0 → 128 ≤ b1.toNat := hc.2
          apply Or.inr
          simp only [List.length_cons, Nat.add_sub_cancel]
          rw [decodeDerValue_cons, decodeDerValue_cons]
          by_cases hb0z : b0.toNat = 0
          · have hb1 : 128 ≤ b1.toNat := hzero hb0z
            have hmul : 128 * 256 ^ tail.length ≤ b1.toNat * 256 ^ tail.length :=
              Nat.mul_le_mul_right _ hb1
            exact Nat.le_trans hmul (Nat.le_trans (Nat.le_add_right _ _) (Nat.le_add_left _ _))
          · have hb0ge1 : 1 ≤ b0.toNat := Nat.pos_of_ne_zero hb0z
            have hlen1 : (b1 :: tail).length = tail.length + 1 := rfl
            rw [hlen1, Nat.pow_succ]
            have h128 : 128 * 256 ^ tail.length ≤ 1 * (256 ^ tail.length * 256) := by
              rw [Nat.one_mul, Nat.mul_comm (256 ^ tail.length) 256]
              exact Nat.mul_le_mul_right _ (by decide)
            have hmul : 1 * (256 ^ tail.length * 256) ≤ b0.toNat * (256 ^ tail.length * 256) :=
              Nat.mul_le_mul_right _ hb0ge1
            exact Nat.le_trans h128 (Nat.le_trans hmul (Nat.le_add_right _ _))

theorem canonicalDerUint_upper_bound (bs : List UInt8) (hc : CanonicalDerUint bs) :
    decodeDerValue bs < 128 * 256 ^ (bs.length - 1) := by
  cases bs with
  | nil => exact False.elim hc
  | cons b0 rest =>
      cases rest with
      | nil =>
          simp only [CanonicalDerUint] at hc
          simp only [decodeDerValue_cons, List.length_nil, Nat.pow_zero, Nat.mul_one,
            decodeDerValue, decodeDerValueAux, Nat.add_zero, List.length_cons, Nat.sub_self]
          omega
      | cons b1 tail =>
          have hb0 : b0.toNat < 128 := hc.1
          rw [decodeDerValue_cons]
          have htail : decodeDerValue (b1 :: tail) < 256 ^ (b1 :: tail).length :=
            decodeDerValue_lt_pow _
          have hb0le : b0.toNat ≤ 127 := Nat.le_pred_of_lt hb0
          have hmul : b0.toNat * 256 ^ (b1 :: tail).length ≤ 127 * 256 ^ (b1 :: tail).length :=
            Nat.mul_le_mul_right _ hb0le
          have hlen : (b0 :: b1 :: tail).length - 1 = (b1 :: tail).length := by simp
          rw [hlen]
          omega

theorem canonicalDerUint_lt_impl (a b : List UInt8)
    (ha : CanonicalDerUint a) (hb : CanonicalDerUint b)
    (hlt : a.length < b.length) :
    decodeDerValue a < decodeDerValue b := by
  have hua : decodeDerValue a < 128 * 256 ^ (a.length - 1) := canonicalDerUint_upper_bound a ha
  have hlb := canonicalDerUint_lower_bound b hb
  cases hlb with
  | inl hblen1 =>
      cases a with
      | nil => exact False.elim ha
      | cons _ _ => simp only [List.length_cons] at hlt; omega
  | inr hblb =>
      have hlenle : a.length - 1 ≤ b.length - 2 := by
        cases a with
        | nil => exact False.elim ha
        | cons _ _ => omega
      have hpowle : 256 ^ (a.length - 1) ≤ 256 ^ (b.length - 2) :=
        Nat.pow_le_pow_right (by decide) hlenle
      have hmulle : 128 * 256 ^ (a.length - 1) ≤ 128 * 256 ^ (b.length - 2) :=
        Nat.mul_le_mul_left 128 hpowle
      exact Nat.lt_of_lt_of_le (Nat.lt_of_lt_of_le hua hmulle) hblb

theorem canonicalDerUint_same_len (a b : List UInt8)
    (ha : CanonicalDerUint a) (hb : CanonicalDerUint b)
    (hval : decodeDerValue a = decodeDerValue b) :
    a.length = b.length := by
  match Nat.lt_trichotomy a.length b.length with
  | Or.inl hlt =>
      have h := canonicalDerUint_lt_impl a b ha hb hlt
      omega
  | Or.inr (Or.inl heq) => exact heq
  | Or.inr (Or.inr hgt) =>
      have h := canonicalDerUint_lt_impl b a hb ha hgt
      omega

/-- Any two canonical DER unsigned integers decoding to the same value are byte-for-byte equal. -/
theorem canonicalDerUint_injective (a b : List UInt8)
    (ha : CanonicalDerUint a) (hb : CanonicalDerUint b)
    (hval : decodeDerValue a = decodeDerValue b) :
    a = b :=
  decodeDerValue_same_len_inj a b (canonicalDerUint_same_len a b ha hb hval) hval

end Emet.Crypto
