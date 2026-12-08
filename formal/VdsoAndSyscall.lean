/-
  Formal in-memory ELF64 vDSO bounds safety and checked monotonic timestamp
  arithmetic models (ADR 0010).
  Traces directly to:
  - `src/runtime/os.rs` (`parse_elf64_vdso_symbol`, `vaddr_to_offset`, `checked_timespec_nanos`)
  - `src/runtime/mod.rs` (`Time.monotonicNanos`)
-/

namespace Emet.VdsoAndSyscall

/-- Size constants matching ELF64 and `u64` limits in `src/runtime/os.rs`. -/
def elfEhdrSize : Nat := 64
def elfPhdrSize : Nat := 56
def elfDynSize : Nat := 16
def elfSymSize : Nat := 24
def elfVerdefSize : Nat := 20
def elfVerdauxSize : Nat := 8
def nsPerSec : Nat := 1000000000
def u64Cap : Nat := 18446744073709551615

/-- Bounds-checked slice predicate `off + len ≤ imageLen`. -/
def sliceInBounds (off len imageLen : Nat) : Prop :=
  off + len ≤ imageLen

/-- Checked addition bounded by `limit`. -/
def checkedAdd (a b limit : Nat) : Option Nat :=
  if a + b ≤ limit then some (a + b) else none

theorem checkedAdd_le (a b limit res : Nat) (h : checkedAdd a b limit = some res) :
    res ≤ limit ∧ res = a + b := by
  unfold checkedAdd at h
  split at h
  · injection h with heq
    subst heq
    rename_i hle
    exact ⟨hle, rfl⟩
  · contradiction

/--
  Translates an ELF64 virtual address `vaddr` using the first `PT_LOAD`
  segment's `(ptLoadVaddr, ptLoadOffset)` into a bounded offset in `[0, imageLen)`.
  Matches `vaddr_to_offset` in `src/runtime/os.rs`.
-/
def vaddrToOffset (vaddr ptLoadVaddr ptLoadOffset imageLen : Nat) : Option Nat :=
  if ptLoadVaddr ≤ vaddr + ptLoadOffset then
    let off := vaddr + ptLoadOffset - ptLoadVaddr
    if off < imageLen then some off else none
  else
    none

theorem vaddrToOffset_lt (vaddr ptLoadVaddr ptLoadOffset imageLen off : Nat)
    (h : vaddrToOffset vaddr ptLoadVaddr ptLoadOffset imageLen = some off) :
    off < imageLen := by
  unfold vaddrToOffset at h
  split at h
  · dsimp only at h
    split at h
    · injection h with heq
      subst heq
      assumption
    · contradiction
  · contradiction

theorem vaddrToOffset_underflow_none (vaddr ptLoadVaddr ptLoadOffset imageLen : Nat)
    (h : vaddr + ptLoadOffset < ptLoadVaddr) :
    vaddrToOffset vaddr ptLoadVaddr ptLoadOffset imageLen = none := by
  unfold vaddrToOffset
  have hnot : ¬ (ptLoadVaddr ≤ vaddr + ptLoadOffset) := Nat.not_le_of_gt h
  simp [hnot]

/--
  Proves that any program header slot `idx < phnum` within a validated
  program header table (`phoff + phnum * phentsize ≤ imageLen`, `phentsize ≥ elfPhdrSize`)
  remains strictly inside `imageLen`.
-/
theorem phdrSlot_in_bounds (phoff phentsize phnum idx imageLen : Nat)
    (hEnt : elfPhdrSize ≤ phentsize)
    (hIdx : idx < phnum)
    (hTbl : phoff + phnum * phentsize ≤ imageLen) :
    sliceInBounds (phoff + idx * phentsize) elfPhdrSize imageLen := by
  unfold sliceInBounds
  have hStep : idx * phentsize + phentsize ≤ phnum * phentsize := by
    have h1 : idx + 1 ≤ phnum := hIdx
    calc
      idx * phentsize + phentsize = (idx + 1) * phentsize := by rw [Nat.succ_mul]
      _ ≤ phnum * phentsize := Nat.mul_le_mul_right phentsize h1
  have h2 : idx * phentsize + elfPhdrSize ≤ idx * phentsize + phentsize :=
    Nat.add_le_add_left hEnt (idx * phentsize)
  calc
    phoff + idx * phentsize + elfPhdrSize
        = phoff + (idx * phentsize + elfPhdrSize) := by rw [Nat.add_assoc]
    _ ≤ phoff + (idx * phentsize + phentsize) := Nat.add_le_add_left h2 phoff
    _ ≤ phoff + phnum * phentsize := Nat.add_le_add_left hStep phoff
    _ ≤ imageLen := hTbl

/--
  Proves that any symbol slot `idx < symCount` within a validated symbol table
  (`symtabOff + symCount * elfSymSize ≤ imageLen`) remains inside `imageLen`.
-/
theorem symSlot_in_bounds (symtabOff symCount idx imageLen : Nat)
    (hIdx : idx < symCount)
    (hTbl : symtabOff + symCount * elfSymSize ≤ imageLen) :
    sliceInBounds (symtabOff + idx * elfSymSize) elfSymSize imageLen := by
  unfold sliceInBounds
  have hStep : idx * elfSymSize + elfSymSize ≤ symCount * elfSymSize := by
    have h1 : idx + 1 ≤ symCount := hIdx
    calc
      idx * elfSymSize + elfSymSize = (idx + 1) * elfSymSize := by rw [Nat.succ_mul]
      _ ≤ symCount * elfSymSize := Nat.mul_le_mul_right elfSymSize h1
  calc
    symtabOff + idx * elfSymSize + elfSymSize
        = symtabOff + (idx * elfSymSize + elfSymSize) := by rw [Nat.add_assoc]
    _ ≤ symtabOff + symCount * elfSymSize := Nat.add_le_add_left hStep symtabOff
    _ ≤ imageLen := hTbl

/-- Abstract validated ELF64 `PT_LOAD` + `PT_DYNAMIC` descriptor. -/
structure PtDynamicLayout where
  imageLen : Nat
  ptLoadOffset : Nat
  ptLoadVaddr : Nat
  ptLoadMemsz : Nat
  dynOffset : Nat
  dynSize : Nat
  strtabVaddr : Nat
  symtabVaddr : Nat
  symCount : Nat

/--
  Bounded resolution of symbol `symIdx` within `PT_LOAD` and `PT_DYNAMIC` bounds.
  Returns `none` if the header is truncated, dynamic table overflows, or `stValue`
  falls outside `[ptLoadOffset, ptLoadOffset + ptLoadMemsz)` or `imageLen`.
-/
def resolveDynamicSymbolOffset (layout : PtDynamicLayout) (symIdx stValue : Nat) : Option Nat :=
  if layout.imageLen < elfEhdrSize then
    none
  else if layout.dynOffset + layout.dynSize > layout.imageLen then
    none
  else if symIdx ≥ layout.symCount then
    none
  else
    match vaddrToOffset layout.strtabVaddr layout.ptLoadVaddr layout.ptLoadOffset layout.imageLen,
          vaddrToOffset layout.symtabVaddr layout.ptLoadVaddr layout.ptLoadOffset layout.imageLen with
    | some _, some symtabOff =>
        if symtabOff + layout.symCount * elfSymSize > layout.imageLen then
          none
        else
          match vaddrToOffset stValue layout.ptLoadVaddr layout.ptLoadOffset layout.imageLen with
          | some resolved =>
              if layout.ptLoadOffset ≤ resolved ∧
                 resolved - layout.ptLoadOffset < layout.ptLoadMemsz then
                some resolved
              else
                none
          | none => none
    | _, _ => none

theorem resolveDynamicSymbolOffset_in_bounds (layout : PtDynamicLayout) (symIdx stValue off : Nat)
    (h : resolveDynamicSymbolOffset layout symIdx stValue = some off) :
    off < layout.imageLen ∧
    layout.ptLoadOffset ≤ off ∧
    off - layout.ptLoadOffset < layout.ptLoadMemsz := by
  unfold resolveDynamicSymbolOffset at h
  split at h
  · contradiction
  · split at h
    · contradiction
    · split at h
      · contradiction
      · cases hStr : vaddrToOffset layout.strtabVaddr layout.ptLoadVaddr layout.ptLoadOffset layout.imageLen <;>
        cases hSym : vaddrToOffset layout.symtabVaddr layout.ptLoadVaddr layout.ptLoadOffset layout.imageLen <;>
        simp [hStr, hSym] at h
        split at h
        · contradiction
        · cases hRes : vaddrToOffset stValue layout.ptLoadVaddr layout.ptLoadOffset layout.imageLen with
          | none => simp [hRes] at h
          | some resolved =>
              simp [hRes] at h
              rcases h with ⟨⟨hGe, hLtMem⟩, rfl⟩
              exact ⟨vaddrToOffset_lt stValue layout.ptLoadVaddr layout.ptLoadOffset layout.imageLen resolved hRes, hGe, hLtMem⟩

theorem resolveDynamicSymbolOffset_truncated_none (layout : PtDynamicLayout) (symIdx stValue : Nat)
    (hShort : layout.imageLen < elfEhdrSize) :
    resolveDynamicSymbolOffset layout symIdx stValue = none := by
  unfold resolveDynamicSymbolOffset
  simp [hShort]

/--
  Checked conversion from kernel `(tv_sec, tv_nsec)` to unsigned `u64` nanoseconds.
  Matches `checked_timespec_nanos` in `src/runtime/os.rs`.
-/
def checkedTimespecNanos (tvSec tvNsec : Int) : Option Nat :=
  if 0 ≤ tvSec ∧ 0 ≤ tvNsec ∧ tvNsec < Int.ofNat nsPerSec then
    let sec := tvSec.toNat
    let nsec := tvNsec.toNat
    let total := sec * nsPerSec + nsec
    if total ≤ u64Cap then some total else none
  else
    none

theorem checkedTimespecNanos_le_u64Cap (tvSec tvNsec : Int) (out : Nat)
    (h : checkedTimespecNanos tvSec tvNsec = some out) :
    out ≤ u64Cap := by
  unfold checkedTimespecNanos at h
  split at h
  · dsimp only at h
    split at h
    · injection h with heq
      subst heq
      assumption
    · contradiction
  · contradiction

theorem checkedTimespecNanos_negative_sec_none (tvSec tvNsec : Int)
    (hNeg : tvSec < 0) :
    checkedTimespecNanos tvSec tvNsec = none := by
  unfold checkedTimespecNanos
  have hNot : ¬ (0 ≤ tvSec ∧ 0 ≤ tvNsec ∧ tvNsec < Int.ofNat nsPerSec) := by
    intro ⟨h0, _⟩
    exact absurd h0 (Int.not_le.mpr hNeg)
  rw [if_neg hNot]

theorem checkedTimespecNanos_invalid_nsec_none (tvSec tvNsec : Int)
    (hBad : tvNsec < 0 ∨ tvNsec ≥ Int.ofNat nsPerSec) :
    checkedTimespecNanos tvSec tvNsec = none := by
  unfold checkedTimespecNanos
  have hNot : ¬ (0 ≤ tvSec ∧ 0 ≤ tvNsec ∧ tvNsec < Int.ofNat nsPerSec) := by
    intro ⟨_, hLow, hHigh⟩
    cases hBad with
    | inl hlt => exact absurd hLow (Int.not_le.mpr hlt)
    | inr hge => exact absurd hHigh (Int.not_lt.mpr hge)
  rw [if_neg hNot]

theorem checkedTimespecNanos_overflow_none (sec nsec : Nat)
    (hSec : 18446744074 ≤ sec) :
    checkedTimespecNanos (Int.ofNat sec) (Int.ofNat nsec) = none := by
  unfold checkedTimespecNanos
  split
  · dsimp only
    have hMul : 18446744074 * nsPerSec ≤ sec * nsPerSec :=
      Nat.mul_le_mul_right nsPerSec hSec
    have hOver : u64Cap < sec * nsPerSec + nsec := by
      have hCap : u64Cap < 18446744074 * nsPerSec := by decide
      exact Nat.lt_of_lt_of_le (Nat.lt_of_lt_of_le hCap hMul) (Nat.le_add_right _ nsec)
    have hNot : ¬ ((Int.ofNat sec).toNat * nsPerSec + (Int.ofNat nsec).toNat ≤ u64Cap) := by
      intro hLe
      have hLe' : sec * nsPerSec + nsec ≤ u64Cap := by simpa [Int.toNat] using hLe
      exact absurd hLe' (Nat.not_le_of_gt hOver)
    rw [if_neg hNot]
  · rfl

theorem checkedTimespecNanos_max_valid :
    checkedTimespecNanos 18446744073 709551615 = some u64Cap := by
  decide

theorem checkedTimespecNanos_one_past_max_none :
    checkedTimespecNanos 18446744073 709551616 = none := by
  decide

theorem checkedTimespecNanos_exact_eq (sec nsec out : Nat)
    (h : checkedTimespecNanos (Int.ofNat sec) (Int.ofNat nsec) = some out) :
    out = sec * nsPerSec + nsec := by
  unfold checkedTimespecNanos at h
  split at h
  · dsimp only at h
    split at h
    · injection h with heq
      simpa [Int.toNat] using heq.symm
    · contradiction
  · contradiction

end Emet.VdsoAndSyscall
