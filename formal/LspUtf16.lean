/-
  Formal model for Emet's LSP UTF-8 <-> UTF-16 position codec (`src/lsp.rs`, ADR 0021).
  Verifies bounds, monotonicity, and exact scalar-boundary round-trip correspondence
  between UTF-8 byte offsets and LSP `(line, character)` UTF-16 code-unit positions
  across ASCII, BMP multi-byte, astral surrogate pairs (len_utf16 = 2), and newlines.
-/

namespace Emet.LspUtf16

/-- Unicode scalar classes by UTF-8 byte width, UTF-16 unit width, and line break. -/
inductive Scalar where
  | lf     -- '\n' (1 UTF-8 byte, 1 UTF-16 unit, line terminator)
  | bmp1   -- U+0000..U+007F excluding '\n' (1 UTF-8 byte, 1 UTF-16 unit)
  | bmp2   -- U+0080..U+07FF (2 UTF-8 bytes, 1 UTF-16 unit)
  | bmp3   -- U+0800..U+FFFF (3 UTF-8 bytes, 1 UTF-16 unit)
  | astral -- U+10000..U+10FFFF (4 UTF-8 bytes, 2 UTF-16 units / surrogate pair)
  deriving DecidableEq, Repr

/-- UTF-8 byte length of a scalar (`char::len_utf8`). -/
def Scalar.utf8Len : Scalar → Nat
  | .lf => 1
  | .bmp1 => 1
  | .bmp2 => 2
  | .bmp3 => 3
  | .astral => 4

/-- UTF-16 code-unit length of a scalar (`char::len_utf16`). -/
def Scalar.utf16Len : Scalar → Nat
  | .lf => 1
  | .bmp1 => 1
  | .bmp2 => 1
  | .bmp3 => 1
  | .astral => 2

theorem Scalar.utf8Len_pos (c : Scalar) : 1 ≤ c.utf8Len := by
  cases c <;> decide

theorem Scalar.utf16Len_pos (c : Scalar) : 1 ≤ c.utf16Len := by
  cases c <;> decide

/-- Zero-based LSP position `(line, character)` using UTF-16 code units. -/
structure LspPos where
  line : Nat
  character : Nat
  deriving DecidableEq, Repr

/-- Lexicographical order on LSP positions. -/
def LspPos.le (a b : LspPos) : Prop :=
  a.line < b.line ∨ (a.line = b.line ∧ a.character ≤ b.character)

theorem LspPos.le_refl (a : LspPos) : a.le a :=
  Or.inr ⟨rfl, Nat.le_refl _⟩

theorem LspPos.le_trans {a b c : LspPos} (hab : a.le b) (hbc : b.le c) : a.le c := by
  rcases hab with h1 | ⟨h1l, h1c⟩ <;> rcases hbc with h2 | ⟨h2l, h2c⟩
  · exact Or.inl (Nat.lt_trans h1 h2)
  · exact Or.inl (by omega)
  · exact Or.inl (by omega)
  · exact Or.inr ⟨h1l.trans h2l, Nat.le_trans h1c h2c⟩

/-- Total UTF-8 byte length of a scalar sequence. -/
def totalUtf8Len : List Scalar → Nat
  | [] => 0
  | c :: cs => c.utf8Len + totalUtf8Len cs

/-- Total UTF-16 unit length of a scalar sequence (for a single line without `\n`). -/
def totalUtf16Len : List Scalar → Nat
  | [] => 0
  | c :: cs => c.utf16Len + totalUtf16Len cs

/-- Exact LSP position after advancing over one scalar. -/
def advancePos (p : LspPos) (c : Scalar) : LspPos :=
  if c == .lf then { line := p.line + 1, character := 0 }
  else { line := p.line, character := p.character + c.utf16Len }

def endPosFrom (p : LspPos) : List Scalar → LspPos
  | [] => p
  | c :: cs => endPosFrom (advancePos p c) cs

def endPos (xs : List Scalar) : LspPos :=
  endPosFrom { line := 0, character := 0 } xs

-- ============================================================================
-- 1. Single-Line UTF-8 <-> UTF-16 Codec & Theorems
-- ============================================================================

/-- Converts a UTF-8 byte offset on a line into a UTF-16 character offset. -/
def utf8ToUtf16Line : List Scalar → Nat → Nat
  | [], _ => 0
  | c :: cs, off =>
      if off < c.utf8Len then 0
      else c.utf16Len + utf8ToUtf16Line cs (off - c.utf8Len)

/-- Converts a UTF-16 character offset on a line into a UTF-8 byte offset. -/
def utf16ToUtf8Line : List Scalar → Nat → Nat
  | [], _ => 0
  | c :: cs, col =>
      if col < c.utf16Len then 0
      else c.utf8Len + utf16ToUtf8Line cs (col - c.utf16Len)

theorem utf8ToUtf16Line_bound (xs : List Scalar) (off : Nat) :
    utf8ToUtf16Line xs off ≤ totalUtf16Len xs := by
  induction xs generalizing off with
  | nil => simp [utf8ToUtf16Line, totalUtf16Len]
  | cons c cs ih =>
      simp only [utf8ToUtf16Line, totalUtf16Len]
      split
      · exact Nat.zero_le _
      · exact Nat.add_le_add_left (ih (off - c.utf8Len)) c.utf16Len

theorem utf16ToUtf8Line_bound (xs : List Scalar) (col : Nat) :
    utf16ToUtf8Line xs col ≤ totalUtf8Len xs := by
  induction xs generalizing col with
  | nil => simp [utf16ToUtf8Line, totalUtf8Len]
  | cons c cs ih =>
      simp only [utf16ToUtf8Line, totalUtf8Len]
      split
      · exact Nat.zero_le _
      · exact Nat.add_le_add_left (ih (col - c.utf16Len)) c.utf8Len

theorem utf8ToUtf16Line_mono (xs : List Scalar) {a b : Nat} (hab : a ≤ b) :
    utf8ToUtf16Line xs a ≤ utf8ToUtf16Line xs b := by
  induction xs generalizing a b with
  | nil => simp [utf8ToUtf16Line]
  | cons c cs ih =>
      simp only [utf8ToUtf16Line]
      by_cases ha : a < c.utf8Len
      · simp [ha]
      · have hb : ¬ b < c.utf8Len := by omega
        simp [ha, hb]
        exact Nat.add_le_add_left (ih (Nat.sub_le_sub_right hab c.utf8Len)) _

theorem utf16ToUtf8Line_mono (xs : List Scalar) {a b : Nat} (hab : a ≤ b) :
    utf16ToUtf8Line xs a ≤ utf16ToUtf8Line xs b := by
  induction xs generalizing a b with
  | nil => simp [utf16ToUtf8Line]
  | cons c cs ih =>
      simp only [utf16ToUtf8Line]
      by_cases ha : a < c.utf16Len
      · simp [ha]
      · have hb : ¬ b < c.utf16Len := by omega
        simp [ha, hb]
        exact Nat.add_le_add_left (ih (Nat.sub_le_sub_right hab c.utf16Len)) _

theorem utf8ToUtf16Line_zero (xs : List Scalar) : utf8ToUtf16Line xs 0 = 0 := by
  cases xs with
  | nil => rfl
  | cons c cs =>
      have h : 0 < c.utf8Len := c.utf8Len_pos
      simp [utf8ToUtf16Line, h]

theorem utf16ToUtf8Line_zero (xs : List Scalar) : utf16ToUtf8Line xs 0 = 0 := by
  cases xs with
  | nil => rfl
  | cons c cs =>
      have h : 0 < c.utf16Len := c.utf16Len_pos
      simp [utf16ToUtf8Line, h]

theorem utf8ToUtf16Line_prefix (xs : List Scalar) (k : Nat) (hk : k ≤ xs.length) :
    utf8ToUtf16Line xs (totalUtf8Len (xs.take k)) = totalUtf16Len (xs.take k) := by
  induction xs generalizing k with
  | nil =>
      simp [utf8ToUtf16Line, totalUtf16Len]
  | cons c cs ih =>
      cases k with
      | zero =>
          simp [List.take, totalUtf8Len, totalUtf16Len, utf8ToUtf16Line_zero]
      | succ k' =>
          simp only [List.length_cons] at hk
          have hk' : k' ≤ cs.length := Nat.le_of_succ_le_succ hk
          simp only [List.take, totalUtf8Len, totalUtf16Len, utf8ToUtf16Line]
          have hnotlt : ¬ (c.utf8Len + totalUtf8Len (cs.take k') < c.utf8Len) := by omega
          simp only [hnotlt, ite_false, Nat.add_sub_cancel_left]
          exact congrArg (c.utf16Len + ·) (ih k' hk')

theorem utf16ToUtf8Line_prefix (xs : List Scalar) (k : Nat) (hk : k ≤ xs.length) :
    utf16ToUtf8Line xs (totalUtf16Len (xs.take k)) = totalUtf8Len (xs.take k) := by
  induction xs generalizing k with
  | nil =>
      simp [utf16ToUtf8Line, totalUtf8Len]
  | cons c cs ih =>
      cases k with
      | zero =>
          simp [List.take, totalUtf8Len, totalUtf16Len, utf16ToUtf8Line_zero]
      | succ k' =>
          simp only [List.length_cons] at hk
          have hk' : k' ≤ cs.length := Nat.le_of_succ_le_succ hk
          simp only [List.take, totalUtf8Len, totalUtf16Len, utf16ToUtf8Line]
          have hnotlt : ¬ (c.utf16Len + totalUtf16Len (cs.take k') < c.utf16Len) := by omega
          simp only [hnotlt, ite_false, Nat.add_sub_cancel_left]
          exact congrArg (c.utf8Len + ·) (ih k' hk')

/-- Single-line round-trip at every scalar boundary `k ≤ xs.length` (UTF-8 → UTF-16 → UTF-8). -/
theorem line_utf8_roundtrip (xs : List Scalar) (k : Nat) (hk : k ≤ xs.length) :
    utf16ToUtf8Line xs (utf8ToUtf16Line xs (totalUtf8Len (xs.take k))) = totalUtf8Len (xs.take k) := by
  rw [utf8ToUtf16Line_prefix xs k hk]
  exact utf16ToUtf8Line_prefix xs k hk

/-- Single-line round-trip at every scalar boundary `k ≤ xs.length` (UTF-16 → UTF-8 → UTF-16). -/
theorem line_utf16_roundtrip (xs : List Scalar) (k : Nat) (hk : k ≤ xs.length) :
    utf8ToUtf16Line xs (utf16ToUtf8Line xs (totalUtf16Len (xs.take k))) = totalUtf16Len (xs.take k) := by
  rw [utf16ToUtf8Line_prefix xs k hk]
  exact utf8ToUtf16Line_prefix xs k hk

-- ============================================================================
-- 2. Multi-Line `(line, character)` <-> UTF-8 Byte Offset Codec & Theorems
-- ============================================================================

/-- Converts a UTF-8 byte offset in `xs` into an LSP `(line, character)` position. -/
def utf8OffsetToLspPosFrom (acc : LspPos) : List Scalar → Nat → LspPos
  | [], _ => acc
  | c :: cs, off =>
      if off < c.utf8Len then acc
      else utf8OffsetToLspPosFrom (advancePos acc c) cs (off - c.utf8Len)

def utf8OffsetToLspPos (xs : List Scalar) (off : Nat) : LspPos :=
  utf8OffsetToLspPosFrom { line := 0, character := 0 } xs off

/-- Converts an LSP `(line, character)` position into a clamped UTF-8 byte offset. -/
def lspPosToUtf8OffsetFrom (cur : LspPos) : List Scalar → LspPos → Nat
  | [], _ => 0
  | c :: cs, target =>
      if target.line < cur.line then 0
      else if target.line = cur.line then
        if c == .lf then 0
        else if target.character < cur.character + c.utf16Len then 0
        else c.utf8Len + lspPosToUtf8OffsetFrom (advancePos cur c) cs target
      else
        c.utf8Len + lspPosToUtf8OffsetFrom (advancePos cur c) cs target

def lspPosToUtf8Offset (xs : List Scalar) (pos : LspPos) : Nat :=
  lspPosToUtf8OffsetFrom { line := 0, character := 0 } xs pos

private theorem advancePos_le (p : LspPos) (c : Scalar) : p.le (advancePos p c) := by
  cases c <;> simp [advancePos, LspPos.le, Nat.le_add_right]

private theorem advancePos_mono {p q : LspPos} (hpq : p.le q) (c : Scalar) :
    (advancePos p c).le (advancePos q c) := by
  rcases hpq with hl | ⟨hl, hc⟩
  · cases c <;> simp [advancePos, LspPos.le] <;> exact Or.inl (by omega)
  · cases c <;> simp [advancePos, LspPos.le]
    · exact Or.inr (by omega)
    all_goals exact Or.inr ⟨by omega, by omega⟩

private theorem utf8OffsetToLspPosFrom_ge_acc (acc : LspPos) (xs : List Scalar) (off : Nat) :
    acc.le (utf8OffsetToLspPosFrom acc xs off) := by
  induction xs generalizing acc off with
  | nil => exact LspPos.le_refl acc
  | cons c cs ih =>
      simp only [utf8OffsetToLspPosFrom]
      split
      · exact LspPos.le_refl acc
      · exact LspPos.le_trans (advancePos_le acc c) (ih (advancePos acc c) (off - c.utf8Len))

private theorem utf8OffsetToLspPosFrom_mono_acc {acc1 acc2 : LspPos} (hacc : acc1.le acc2)
    (xs : List Scalar) {a b : Nat} (hab : a ≤ b) :
    (utf8OffsetToLspPosFrom acc1 xs a).le (utf8OffsetToLspPosFrom acc2 xs b) := by
  induction xs generalizing acc1 acc2 a b with
  | nil => exact hacc
  | cons c cs ih =>
      simp only [utf8OffsetToLspPosFrom]
      by_cases ha : a < c.utf8Len
      · simp only [ha, ite_true]
        exact LspPos.le_trans hacc (utf8OffsetToLspPosFrom_ge_acc acc2 (c :: cs) b)
      · have hb : ¬ b < c.utf8Len := by omega
        simp only [ha, hb, ite_false]
        exact ih (advancePos_mono hacc c) (Nat.sub_le_sub_right hab c.utf8Len)

/-- `utf8OffsetToLspPos` is monotonic with respect to byte offset. -/
theorem utf8OffsetToLspPos_mono (xs : List Scalar) {a b : Nat} (hab : a ≤ b) :
    (utf8OffsetToLspPos xs a).le (utf8OffsetToLspPos xs b) :=
  utf8OffsetToLspPosFrom_mono_acc (LspPos.le_refl _) xs hab

/-- `lspPosToUtf8Offset` is always bounded by `totalUtf8Len xs`. -/
theorem lspPosToUtf8OffsetFrom_bound (cur : LspPos) (xs : List Scalar) (pos : LspPos) :
    lspPosToUtf8OffsetFrom cur xs pos ≤ totalUtf8Len xs := by
  induction xs generalizing cur with
  | nil => simp [lspPosToUtf8OffsetFrom, totalUtf8Len]
  | cons c cs ih =>
      simp only [lspPosToUtf8OffsetFrom, totalUtf8Len]
      split
      · exact Nat.zero_le _
      · split
        · split
          · exact Nat.zero_le _
          · split
            · exact Nat.zero_le _
            · exact Nat.add_le_add_left (ih _) _
        · exact Nat.add_le_add_left (ih _) _

theorem lspPosToUtf8Offset_bound (xs : List Scalar) (pos : LspPos) :
    lspPosToUtf8Offset xs pos ≤ totalUtf8Len xs :=
  lspPosToUtf8OffsetFrom_bound _ xs pos

/-- `lspPosToUtf8Offset` is monotonic with respect to lexicographical `LspPos` order. -/
theorem lspPosToUtf8OffsetFrom_mono (cur : LspPos) (xs : List Scalar) {p q : LspPos} (hpq : p.le q) :
    lspPosToUtf8OffsetFrom cur xs p ≤ lspPosToUtf8OffsetFrom cur xs q := by
  induction xs generalizing cur with
  | nil => simp [lspPosToUtf8OffsetFrom]
  | cons c cs ih =>
      simp only [lspPosToUtf8OffsetFrom]
      by_cases hpl : p.line < cur.line
      · simp [hpl]
      · by_cases hpe : p.line = cur.line
        · have hnot_ql : ¬ q.line < cur.line := by
            rcases hpq with hlt | ⟨heq, _⟩ <;> omega
          by_cases hqe : q.line = cur.line
          · by_cases hlf : c == .lf
            · simp [hpl, hpe, hnot_ql, hqe, hlf]
            · by_cases hpc : p.character < cur.character + c.utf16Len
              · simp [hpl, hpe, hnot_ql, hqe, hlf, hpc]
              · have hqc : ¬ q.character < cur.character + c.utf16Len := by
                  rcases hpq with hlt | ⟨_, hle⟩ <;> omega
                simp [hpl, hpe, hnot_ql, hqe, hlf, hpc, hqc]
                exact Nat.add_le_add_left (ih (advancePos cur c)) _
          · by_cases hlf : c == .lf
            · simp [hpl, hpe, hnot_ql, hqe, hlf]
            · by_cases hpc : p.character < cur.character + c.utf16Len
              · simp [hpl, hpe, hnot_ql, hqe, hlf, hpc]
              · simp [hpl, hpe, hnot_ql, hqe, hlf, hpc]
                exact Nat.add_le_add_left (ih (advancePos cur c)) _
        · have hpgt : cur.line < p.line := by omega
          have hqgt : cur.line < q.line := by
            rcases hpq with hlt | ⟨heq, _⟩ <;> omega
          have hnot_ql : ¬ q.line < cur.line := by omega
          have hnot_qe : ¬ q.line = cur.line := by omega
          simp only [hpl, hpe, hnot_ql, hnot_qe, ite_false]
          exact Nat.add_le_add_left (ih (advancePos cur c)) _

theorem lspPosToUtf8Offset_mono (xs : List Scalar) {p q : LspPos} (hpq : p.le q) :
    lspPosToUtf8Offset xs p ≤ lspPosToUtf8Offset xs q :=
  lspPosToUtf8OffsetFrom_mono _ xs hpq

private theorem utf8OffsetToLspPosFrom_zero (acc : LspPos) (xs : List Scalar) :
    utf8OffsetToLspPosFrom acc xs 0 = acc := by
  cases xs with
  | nil => rfl
  | cons c cs =>
      have h : 0 < c.utf8Len := c.utf8Len_pos
      simp [utf8OffsetToLspPosFrom, h]

private theorem utf8OffsetToLspPosFrom_prefix (acc : LspPos) (xs : List Scalar) (k : Nat)
    (hk : k ≤ xs.length) :
    utf8OffsetToLspPosFrom acc xs (totalUtf8Len (xs.take k)) =
      endPosFrom acc (xs.take k) := by
  induction xs generalizing acc k with
  | nil => simp [utf8OffsetToLspPosFrom, endPosFrom]
  | cons c cs ih =>
      cases k with
      | zero =>
          simp [List.take, totalUtf8Len, endPosFrom, utf8OffsetToLspPosFrom_zero]
      | succ k' =>
          simp only [List.length_cons] at hk
          have hk' : k' ≤ cs.length := Nat.le_of_succ_le_succ hk
          simp only [List.take, totalUtf8Len, endPosFrom, utf8OffsetToLspPosFrom]
          have hnotlt : ¬ (c.utf8Len + totalUtf8Len (cs.take k') < c.utf8Len) := by omega
          simp only [hnotlt, ite_false, Nat.add_sub_cancel_left]
          exact ih (advancePos acc c) k' hk'

private theorem lspPosToUtf8OffsetFrom_cur (cur : LspPos) (xs : List Scalar) :
    lspPosToUtf8OffsetFrom cur xs cur = 0 := by
  cases xs with
  | nil => rfl
  | cons c cs =>
      simp only [lspPosToUtf8OffsetFrom, Nat.lt_irrefl, ite_false, ite_true]
      cases c <;> simp [Scalar.utf16Len] <;> omega

private theorem lspPosToUtf8OffsetFrom_prefix (cur : LspPos) (xs : List Scalar) (k : Nat)
    (hk : k ≤ xs.length) :
    lspPosToUtf8OffsetFrom cur xs (endPosFrom cur (xs.take k)) =
      totalUtf8Len (xs.take k) := by
  induction xs generalizing cur k with
  | nil => simp [lspPosToUtf8OffsetFrom, totalUtf8Len]
  | cons c cs ih =>
      cases k with
      | zero =>
          simp [List.take, endPosFrom, totalUtf8Len, lspPosToUtf8OffsetFrom_cur]
      | succ k' =>
          simp only [List.length_cons] at hk
          have hk' : k' ≤ cs.length := Nat.le_of_succ_le_succ hk
          simp only [List.take, endPosFrom, totalUtf8Len]
          have hge : (advancePos cur c).le (endPosFrom (advancePos cur c) (cs.take k')) := by
            rw [← utf8OffsetToLspPosFrom_prefix (advancePos cur c) cs k' hk']
            exact utf8OffsetToLspPosFrom_ge_acc _ _ _
          have ih' := ih (advancePos cur c) k' hk'
          simp only [lspPosToUtf8OffsetFrom]
          by_cases hlf : c == .lf
          · have hadv_line : (advancePos cur c).line = cur.line + 1 := by
              simp [advancePos, hlf]
            have hnot_lt : ¬ (endPosFrom (advancePos cur c) (cs.take k')).line < cur.line := by
              rcases hge with h1 | ⟨h1, _⟩ <;> omega
            have hne : (endPosFrom (advancePos cur c) (cs.take k')).line ≠ cur.line := by
              rcases hge with h1 | ⟨h1, _⟩ <;> omega
            simp only [hnot_lt, hne, ite_false]
            exact congrArg (c.utf8Len + ·) ih'
          · have hadv_line : (advancePos cur c).line = cur.line := by
              simp [advancePos, hlf]
            have hadv_char : (advancePos cur c).character = cur.character + c.utf16Len := by
              simp [advancePos, hlf]
            rcases hge with hgt | ⟨heq, hch⟩
            · have hnot_lt : ¬ (endPosFrom (advancePos cur c) (cs.take k')).line < cur.line := by omega
              have hne : (endPosFrom (advancePos cur c) (cs.take k')).line ≠ cur.line := by omega
              simp only [hnot_lt, hne, ite_false]
              exact congrArg (c.utf8Len + ·) ih'
            · have hline_eq : (endPosFrom (advancePos cur c) (cs.take k')).line = cur.line := by omega
              have hnot_lt : ¬ (endPosFrom (advancePos cur c) (cs.take k')).line < cur.line := by omega
              have hnot_char : ¬ (endPosFrom (advancePos cur c) (cs.take k')).character <
                  cur.character + c.utf16Len := by omega
              simp only [hnot_lt, hline_eq, Nat.lt_irrefl, hlf, hnot_char, ite_false, ite_true]
              exact congrArg (c.utf8Len + ·) ih'

/-- Full multi-line round-trip at any scalar boundary `k ≤ xs.length` (UTF-8 → LSP Pos → UTF-8). -/
theorem utf8_lspPos_roundtrip (xs : List Scalar) (k : Nat) (hk : k ≤ xs.length) :
    lspPosToUtf8Offset xs (utf8OffsetToLspPos xs (totalUtf8Len (xs.take k))) =
      totalUtf8Len (xs.take k) := by
  simp only [utf8OffsetToLspPos, lspPosToUtf8Offset]
  rw [utf8OffsetToLspPosFrom_prefix _ xs k hk]
  exact lspPosToUtf8OffsetFrom_prefix _ xs k hk

/-- Full multi-line round-trip at any scalar boundary `k ≤ xs.length` (LSP Pos → UTF-8 → LSP Pos). -/
theorem lspPos_utf8_roundtrip (xs : List Scalar) (k : Nat) (hk : k ≤ xs.length) :
    utf8OffsetToLspPos xs (lspPosToUtf8Offset xs (endPos (xs.take k))) =
      endPos (xs.take k) := by
  simp only [utf8OffsetToLspPos, lspPosToUtf8Offset, endPos]
  rw [lspPosToUtf8OffsetFrom_prefix _ xs k hk]
  exact utf8OffsetToLspPosFrom_prefix _ xs k hk

-- ============================================================================
-- 3. Boundary Verification Cases (ADR 0021 I1)
-- ============================================================================

theorem boundary_empty_text :
    utf8OffsetToLspPos [] 0 = { line := 0, character := 0 } := rfl

theorem boundary_astral_surrogate_pair :
    let doc := [Scalar.astral, Scalar.bmp1]
    utf8OffsetToLspPos doc 4 = { line := 0, character := 2 } ∧
      lspPosToUtf8Offset doc { line := 0, character := 2 } = 4 := by
  decide

theorem boundary_multiline_astral_and_bmp :
    let doc := [Scalar.astral, Scalar.lf, Scalar.bmp3, Scalar.bmp1]
    utf8OffsetToLspPos doc 8 = { line := 1, character := 1 } ∧
      lspPosToUtf8Offset doc { line := 1, character := 1 } = 8 := by
  decide

end Emet.LspUtf16
