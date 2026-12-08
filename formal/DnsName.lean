/-
  Formal DNS compressed-name decoder termination and size/hop bounds (ADR 0011).
  Traces directly to:
  - `src/runtime/dns.rs` (`read_name`, `NON_ENCODED_NAME_MAX`, `MAX_POINTER_JUMPS`)
-/

namespace Emet.DnsName

/-- Maximum non-encoded DNS domain name length (aligned with Go `nonEncodedNameMax = 254`). -/
def nonEncodedNameMax : Nat := 254

/-- Maximum compression pointer jumps allowed in `read_name`. -/
def maxPointerJumps : Nat := 64

/-- ASCII dot `'.'` byte value (`0x2E = 46`). -/
def dotByte : UInt8 := 46

/-- Outcome status of decoding a DNS wire-format name. -/
inductive DecodeStatus where
  | ok
  | malformed
  deriving DecidableEq, Repr

/-- Result produced by the bounded DNS name decoder. -/
structure DecodeResult where
  status : DecodeStatus
  finalHops : Nat
  finalLen : Nat
  deriving DecidableEq, Repr

/-- Checks whether a label slice `[idx, idx + len)` contains `'.'` or hits out-of-bounds. -/
def hasDotInSlice : List UInt8 → Nat → Nat → Bool
  | _, _, 0 => false
  | msg, idx, len + 1 =>
      match msg.get? idx with
      | some b => (b == dotByte) || hasDotInSlice msg (idx + 1) len
      | none => true

/-- Potential function strictly decreasing on every recursive pointer jump or label step. -/
def potential (hops decodedLen : Nat) : Nat :=
  (maxPointerJumps - hops) + (nonEncodedNameMax - decodedLen)

private theorem jump_potential_lt {hops decodedLen : Nat}
    (hJump : hops < maxPointerJumps) :
    potential (hops + 1) decodedLen < potential hops decodedLen := by
  unfold potential
  have hSub : maxPointerJumps - (hops + 1) < maxPointerJumps - hops := by
    omega
  exact Nat.add_lt_add_right hSub (nonEncodedNameMax - decodedLen)

private theorem label_potential_lt {hops decodedLen llen : Nat}
    (hPos : 0 < llen)
    (hRoom : decodedLen + llen < nonEncodedNameMax) :
    potential hops (decodedLen + llen + 1) < potential hops decodedLen := by
  unfold potential
  have hSub : nonEncodedNameMax - (decodedLen + llen + 1) < nonEncodedNameMax - decodedLen := by
    omega
  exact Nat.add_lt_add_left hSub (maxPointerJumps - hops)

/--
  State-machine decoder on `(offset, hops, decodedLen)` modeling `read_name`
  in `src/runtime/dns.rs`.
  Every recursive step strictly decreases `potential hops decodedLen`, guaranteeing
  finite termination even on cyclic compression pointers or oversized labels.
-/
def decodeLoop (msg : List UInt8) (offset hops decodedLen : Nat) : DecodeResult :=
  if hops ≤ maxPointerJumps ∧ decodedLen ≤ nonEncodedNameMax then
    match msg.get? offset with
    | none => ⟨.malformed, hops, decodedLen⟩
    | some lenByte =>
        let tag := lenByte.toNat &&& 0xC0
        if lenByte.toNat == 0 then
          let finalLen := if decodedLen == 0 then 1 else decodedLen
          ⟨.ok, hops, finalLen⟩
        else if tag == 0xC0 then
          match msg.get? (offset + 1) with
          | none => ⟨.malformed, hops, decodedLen⟩
          | some loByte =>
              let ptrOff := ((lenByte.toNat &&& 0x3F) * 256) + loByte.toNat
              if ptrOff ≥ msg.length then
                ⟨.malformed, hops, decodedLen⟩
              else if hJump : hops < maxPointerJumps then
                decodeLoop msg ptrOff (hops + 1) decodedLen
              else
                ⟨.malformed, hops, decodedLen⟩
        else if tag != 0 then
          ⟨.malformed, hops, decodedLen⟩
        else
          let llen := lenByte.toNat
          let labelStart := offset + 1
          if labelStart + llen > msg.length then
            ⟨.malformed, hops, decodedLen⟩
          else if hasDotInSlice msg labelStart llen then
            ⟨.malformed, hops, decodedLen⟩
          else if hRoom : 0 < llen ∧ decodedLen + llen < nonEncodedNameMax then
            decodeLoop msg (labelStart + llen) hops (decodedLen + llen + 1)
          else
            ⟨.malformed, hops, decodedLen⟩
  else
    ⟨.malformed, hops, decodedLen⟩
termination_by potential hops decodedLen
decreasing_by
  · exact jump_potential_lt hJump
  · exact label_potential_lt hRoom.1 hRoom.2

/-- Top-level entry point starting from `(offset, hops = 0, decodedLen = 0)`. -/
def decodeName (msg : List UInt8) (offset : Nat) : DecodeResult :=
  decodeLoop msg offset 0 0

/--
  Proves that from any bounded state `(hops ≤ 64, decodedLen ≤ 254)`,
  `decodeLoop` terminates with `finalHops ≤ 64` and `finalLen ≤ 254`.
-/
theorem decodeLoop_bounds (msg : List UInt8) (offset hops decodedLen : Nat)
    (hHops : hops ≤ maxPointerJumps)
    (hLen : decodedLen ≤ nonEncodedNameMax) :
    (decodeLoop msg offset hops decodedLen).finalHops ≤ maxPointerJumps ∧
    (decodeLoop msg offset hops decodedLen).finalLen ≤ nonEncodedNameMax := by
  rw [decodeLoop]
  have hBounds : hops ≤ maxPointerJumps ∧ decodedLen ≤ nonEncodedNameMax := ⟨hHops, hLen⟩
  rw [if_pos hBounds]
  cases msg.get? offset with
  | none => exact ⟨hHops, hLen⟩
  | some lenByte =>
      simp only
      by_cases hZero : lenByte.toNat = 0
      · rw [if_pos (by simp [hZero])]
        constructor
        · exact hHops
        · by_cases hDec0 : decodedLen = 0
          · simp [hDec0, nonEncodedNameMax]
          · simp [hDec0, hLen]
      · rw [if_neg (by simp [hZero])]
        by_cases hPtr : (lenByte.toNat &&& 0xC0) = 0xC0
        · rw [if_pos (by simp [hPtr])]
          cases msg.get? (offset + 1) with
          | none => exact ⟨hHops, hLen⟩
          | some loByte =>
              simp only
              by_cases hOob : (lenByte.toNat &&& 0x3F) * 256 + loByte.toNat ≥ msg.length
              · rw [if_pos hOob]
                exact ⟨hHops, hLen⟩
              · rw [if_neg hOob]
                by_cases hJump : hops < maxPointerJumps
                · rw [dif_pos hJump]
                  exact decodeLoop_bounds msg _ (hops + 1) decodedLen hJump hLen
                · rw [dif_neg hJump]
                  exact ⟨hHops, hLen⟩
        · rw [if_neg (by simp [hPtr])]
          by_cases hTag : (lenByte.toNat &&& 0xC0) ≠ 0
          · rw [if_pos (by simp [hTag])]
            exact ⟨hHops, hLen⟩
          · rw [if_neg (by simp [hTag])]
            by_cases hTrunc : offset + 1 + lenByte.toNat > msg.length
            · rw [if_pos hTrunc]
              exact ⟨hHops, hLen⟩
            · rw [if_neg hTrunc]
              by_cases hDot : hasDotInSlice msg (offset + 1) lenByte.toNat = true
              · rw [if_pos hDot]
                exact ⟨hHops, hLen⟩
              · rw [if_neg hDot]
                by_cases hRoom : 0 < lenByte.toNat ∧ decodedLen + lenByte.toNat < nonEncodedNameMax
                · rw [dif_pos hRoom]
                  have hNextLen : decodedLen + lenByte.toNat + 1 ≤ nonEncodedNameMax := hRoom.2
                  exact decodeLoop_bounds msg _ hops (decodedLen + lenByte.toNat + 1) hHops hNextLen
                · rw [dif_neg hRoom]
                  exact ⟨hHops, hLen⟩
termination_by potential hops decodedLen
decreasing_by
  · exact jump_potential_lt hJump
  · exact label_potential_lt hRoom.1 hRoom.2

/-- Main invariant theorem: for any byte packet and start offset, `decodeName`
    terminates with `finalHops ≤ 64` and `finalLen ≤ 254`. -/
theorem decodeName_bounds (msg : List UInt8) (offset : Nat) :
    (decodeName msg offset).finalHops ≤ maxPointerJumps ∧
    (decodeName msg offset).finalLen ≤ nonEncodedNameMax := by
  unfold decodeName
  exact decodeLoop_bounds msg offset 0 0 (Nat.zero_le _) (Nat.zero_le _)

/-- Root label `[0]` decodes successfully with length `1` (`"."`). -/
theorem root_label_verified :
    decodeName [0] 0 = ⟨.ok, 0, 1⟩ := by
  decide

private theorem pointer_cycle_loop_aux (k : Nat) (hk : k ≤ maxPointerJumps) :
    decodeLoop [0xC0, 0x00] 0 (maxPointerJumps - k) 0 = ⟨.malformed, maxPointerJumps, 0⟩ := by
  induction k with
  | zero =>
      rw [decodeLoop]
      have hBounds : maxPointerJumps - 0 ≤ maxPointerJumps ∧ 0 ≤ nonEncodedNameMax := by
        simp [maxPointerJumps, nonEncodedNameMax]
      rw [if_pos hBounds]
      simp [maxPointerJumps]
  | succ k ih =>
      have hk' : k ≤ maxPointerJumps := Nat.le_of_succ_le hk
      have hBounds : maxPointerJumps - (k + 1) ≤ maxPointerJumps ∧ 0 ≤ nonEncodedNameMax := by
        omega
      have hJump : maxPointerJumps - (k + 1) < maxPointerJumps := by omega
      have hNext : maxPointerJumps - (k + 1) + 1 = maxPointerJumps - k := by omega
      rw [decodeLoop, if_pos hBounds]
      have hByte : ([0xC0, 0x00] : List UInt8).get? 0 = some 0xC0 := rfl
      have hNextByte : ([0xC0, 0x00] : List UInt8).get? 1 = some 0x00 := rfl
      simp only [hByte, hNextByte]
      have hNe0 : ((0xC0 : UInt8).toNat == 0) = false := by decide
      have hTagC0 : ((0xC0 : UInt8).toNat &&& 0xC0 == 0xC0) = true := by decide
      have hPtrIn : ¬ (((0xC0 : UInt8).toNat &&& 0x3F) * 256 + (0x00 : UInt8).toNat ≥ ([0xC0, 0x00] : List UInt8).length) := by decide
      rw [if_neg (by simp [hNe0]), if_pos hTagC0, if_neg hPtrIn, dif_pos hJump]
      rw [show ((0xC0 : UInt8).toNat &&& 0x3F) * 256 + (0x00 : UInt8).toNat = 0 by decide]
      rw [hNext]
      exact ih hk'

/-- Self-referential compression pointer `[0xC0, 0x00]` terminates at `64` jumps with `.malformed`. -/
theorem pointer_cycle_rejected :
    (decodeName [0xC0, 0x00] 0).status = .malformed ∧
    (decodeName [0xC0, 0x00] 0).finalHops = maxPointerJumps := by
  have h : decodeName [0xC0, 0x00] 0 = ⟨.malformed, maxPointerJumps, 0⟩ := by
    unfold decodeName
    simpa [maxPointerJumps] using pointer_cycle_loop_aux maxPointerJumps (Nat.le_refl _)
  simp [h]

/-- Label containing an embedded `'.'` (`0x2E`) is rejected as `.malformed`. -/
theorem embedded_dot_rejected :
    (decodeName [3, 97, 46, 98, 0] 0).status = .malformed := by
  decide

/-- Any label step exceeding `nonEncodedNameMax = 254` stops immediately with `.malformed`
    and preserves `finalLen ≤ 254`. -/
theorem decodeLoop_rejects_over_254 (msg : List UInt8) (offset hops decodedLen : Nat)
    (lenByte : UInt8)
    (hHops : hops ≤ maxPointerJumps)
    (hLen : decodedLen ≤ nonEncodedNameMax)
    (hByte : msg.get? offset = some lenByte)
    (hNe0 : lenByte.toNat ≠ 0)
    (hTag0 : (lenByte.toNat &&& 0xC0) = 0)
    (hOver : nonEncodedNameMax ≤ decodedLen + lenByte.toNat) :
    (decodeLoop msg offset hops decodedLen).status = .malformed ∧
    (decodeLoop msg offset hops decodedLen).finalLen ≤ nonEncodedNameMax := by
  rw [decodeLoop, if_pos ⟨hHops, hLen⟩, hByte]
  have hZeroF : (lenByte.toNat == 0) = false := by
    cases h : (lenByte.toNat == 0) <;> simp_all
  have hPtrF : ((lenByte.toNat &&& 0xC0) == 0xC0) = false := by
    simp [hTag0]
  have hTagF : ((lenByte.toNat &&& 0xC0) != 0) = false := by
    simp [hTag0]
  simp only [hZeroF, hPtrF, hTagF]
  rw [if_neg (by decide), if_neg (by decide), if_neg (by decide)]
  by_cases hTrunc : offset + 1 + lenByte.toNat > msg.length
  · rw [if_pos hTrunc]
    exact ⟨rfl, hLen⟩
  · rw [if_neg hTrunc]
    by_cases hDot : hasDotInSlice msg (offset + 1) lenByte.toNat = true
    · rw [if_pos hDot]
      exact ⟨rfl, hLen⟩
    · rw [if_neg hDot]
      have hNotRoom : ¬ (0 < lenByte.toNat ∧ decodedLen + lenByte.toNat < nonEncodedNameMax) := by
        omega
      rw [dif_neg hNotRoom]
      exact ⟨rfl, hLen⟩

end Emet.DnsName
