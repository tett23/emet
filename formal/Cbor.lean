/-
  Formal model for Emet's RFC 8949 Section 4.1 CBOR preferred-serialization
  header roundtrip uniqueness and depth-bounded decoding (`DEFAULT_MAX_CBOR_DEPTH = 256`,
  ADR 0018).
  Traces directly to `src/cbor.rs`:
  - `read_uint_arg` / RFC 8949 Section 4.1 shortest form (`encodeHead`, `decodeHead`,
    `decodeHead_encodeHead_roundtrip`, `decodeHead_canonical_unique`)
  - `DEFAULT_MAX_CBOR_DEPTH = 256` and bounded container decoding
    (`maxCborDepth`, `decodeCborFuel`, `decodeCborFuel_depth_le`,
     `cbor_depth_256_bounded`)
-/

namespace Emet.Cbor

-- ============================================================================
-- 1. RFC 8949 Section 4.1 Shortest Header Encoding and Canonical Decoding
-- ============================================================================

/-- Encodes a 16-bit unsigned integer in big-endian byte order. -/
def encodeU16 (n : Nat) : List Nat :=
  [n / 256, n % 256]

/-- Decodes two big-endian bytes into a 16-bit unsigned integer. -/
def decodeU16 (b1 b0 : Nat) : Nat :=
  b1 * 256 + b0

/-- Encodes a 32-bit unsigned integer in big-endian byte order. -/
def encodeU32 (n : Nat) : List Nat :=
  encodeU16 (n / 65536) ++ encodeU16 (n % 65536)

/-- Decodes four big-endian bytes into a 32-bit unsigned integer. -/
def decodeU32 (b3 b2 b1 b0 : Nat) : Nat :=
  decodeU16 b3 b2 * 65536 + decodeU16 b1 b0

/-- Encodes a 64-bit unsigned integer in big-endian byte order. -/
def encodeU64 (n : Nat) : List Nat :=
  encodeU32 (n / 4294967296) ++ encodeU32 (n % 4294967296)

/-- Decodes eight big-endian bytes into a 64-bit unsigned integer. -/
def decodeU64 (b7 b6 b5 b4 b3 b2 b1 b0 : Nat) : Nat :=
  decodeU32 b7 b6 b5 b4 * 4294967296 + decodeU32 b3 b2 b1 b0

/--
  Encodes a CBOR data item head (`major` in `0..8`, `n < 2^64`) using the
  shortest representation required by RFC 8949 Section 4.1.
-/
def encodeHead (major n : Nat) : Option (List Nat) :=
  if major < 8 then
    if n < 24 then
      some [major * 32 + n]
    else if n < 256 then
      some [major * 32 + 24, n]
    else if n < 65536 then
      some ((major * 32 + 25) :: encodeU16 n)
    else if n < 4294967296 then
      some ((major * 32 + 26) :: encodeU32 n)
    else if n < 2 ^ 64 then
      some ((major * 32 + 27) :: encodeU64 n)
    else
      none
  else
    none

/--
  Decodes a CBOR data item head from a byte list, strictly enforcing
  RFC 8949 Section 4.1 shortest forms and rejecting indefinite length (`31`)
  and reserved additional info (`28..30`).
-/
def decodeHead : List Nat → Option (Nat × Nat × List Nat)
  | [] => none
  | ib :: rest =>
      if ib < 256 then
        let major := ib / 32
        let info := ib % 32
        if info < 24 then
          some (major, info, rest)
        else if info = 24 then
          match rest with
          | b0 :: tail =>
              if b0 < 256 ∧ 24 ≤ b0 then some (major, b0, tail) else none
          | [] => none
        else if info = 25 then
          match rest with
          | b1 :: b0 :: tail =>
              let v := decodeU16 b1 b0
              if b1 < 256 ∧ b0 < 256 ∧ 256 ≤ v then some (major, v, tail) else none
          | _ => none
        else if info = 26 then
          match rest with
          | b3 :: b2 :: b1 :: b0 :: tail =>
              let v := decodeU32 b3 b2 b1 b0
              if b3 < 256 ∧ b2 < 256 ∧ b1 < 256 ∧ b0 < 256 ∧ 65536 ≤ v then
                some (major, v, tail)
              else
                none
          | _ => none
        else if info = 27 then
          match rest with
          | b7 :: b6 :: b5 :: b4 :: b3 :: b2 :: b1 :: b0 :: tail =>
              let v := decodeU64 b7 b6 b5 b4 b3 b2 b1 b0
              if b7 < 256 ∧ b6 < 256 ∧ b5 < 256 ∧ b4 < 256 ∧
                 b3 < 256 ∧ b2 < 256 ∧ b1 < 256 ∧ b0 < 256 ∧ 4294967296 ≤ v then
                some (major, v, tail)
              else
                none
          | _ => none
        else
          none
      else
        none

private theorem decodeU16_encodeU16 {n : Nat} :
    decodeU16 (n / 256) (n % 256) = n := by
  unfold decodeU16
  omega

private theorem encodeU16_decodeU16 {b1 b0 : Nat} (_hb1 : b1 < 256) (hb0 : b0 < 256) :
    encodeU16 (decodeU16 b1 b0) = [b1, b0] := by
  unfold encodeU16 decodeU16
  have h1 : (b1 * 256 + b0) / 256 = b1 := by omega
  have h0 : (b1 * 256 + b0) % 256 = b0 := by omega
  simp [h1, h0]

private theorem decodeU32_encodeU32 {n : Nat} :
    decodeU32 ((n / 65536) / 256) ((n / 65536) % 256) ((n % 65536) / 256) ((n % 65536) % 256) = n := by
  unfold decodeU32 decodeU16
  omega

private theorem encodeU32_decodeU32 {b3 b2 b1 b0 : Nat}
    (_hb3 : b3 < 256) (hb2 : b2 < 256) (hb1 : b1 < 256) (hb0 : b0 < 256) :
    encodeU32 (decodeU32 b3 b2 b1 b0) = [b3, b2, b1, b0] := by
  unfold encodeU32 encodeU16 decodeU32 decodeU16
  have hhi : ( (b3 * 256 + b2) * 65536 + (b1 * 256 + b0) ) / 65536 = b3 * 256 + b2 := by omega
  have hlo : ( (b3 * 256 + b2) * 65536 + (b1 * 256 + b0) ) % 65536 = b1 * 256 + b0 := by omega
  rw [hhi, hlo]
  have h3 : (b3 * 256 + b2) / 256 = b3 := by omega
  have h2 : (b3 * 256 + b2) % 256 = b2 := by omega
  have h1 : (b1 * 256 + b0) / 256 = b1 := by omega
  have h0 : (b1 * 256 + b0) % 256 = b0 := by omega
  simp [h3, h2, h1, h0]

private theorem decodeU64_encodeU64 {n : Nat} :
    decodeU64
      (((n / 4294967296) / 65536) / 256) (((n / 4294967296) / 65536) % 256)
      (((n / 4294967296) % 65536) / 256) (((n / 4294967296) % 65536) % 256)
      (((n % 4294967296) / 65536) / 256) (((n % 4294967296) / 65536) % 256)
      (((n % 4294967296) % 65536) / 256) (((n % 4294967296) % 65536) % 256) = n := by
  unfold decodeU64 decodeU32 decodeU16
  omega

private theorem encodeU64_decodeU64 {b7 b6 b5 b4 b3 b2 b1 b0 : Nat}
    (hb7 : b7 < 256) (hb6 : b6 < 256) (hb5 : b5 < 256) (hb4 : b4 < 256)
    (hb3 : b3 < 256) (hb2 : b2 < 256) (hb1 : b1 < 256) (hb0 : b0 < 256) :
    encodeU64 (decodeU64 b7 b6 b5 b4 b3 b2 b1 b0) = [b7, b6, b5, b4, b3, b2, b1, b0] := by
  unfold encodeU64 decodeU64
  have hhi :
      (decodeU32 b7 b6 b5 b4 * 4294967296 + decodeU32 b3 b2 b1 b0) / 4294967296 =
        decodeU32 b7 b6 b5 b4 := by
    unfold decodeU32 decodeU16
    omega
  have hlo :
      (decodeU32 b7 b6 b5 b4 * 4294967296 + decodeU32 b3 b2 b1 b0) % 4294967296 =
        decodeU32 b3 b2 b1 b0 := by
    unfold decodeU32 decodeU16
    omega
  rw [hhi, hlo]
  rw [encodeU32_decodeU32 hb7 hb6 hb5 hb4, encodeU32_decodeU32 hb3 hb2 hb1 hb0]
  rfl

/-- Every valid CBOR head `(major < 8, n < 2^64)` encodes in shortest form and decodes uniquely back. -/
theorem decodeHead_encodeHead_roundtrip (major n : Nat) (tail : List Nat)
    (hm : major < 8) (hn : n < 2 ^ 64) :
    ∃ hdr, encodeHead major n = some hdr ∧ decodeHead (hdr ++ tail) = some (major, n, tail) := by
  unfold encodeHead
  simp only [hm, ↓reduceIte]
  by_cases h24 : n < 24
  · refine ⟨[major * 32 + n], by simp [h24], ?_⟩
    have hib : major * 32 + n < 256 := by omega
    have hmaj : (major * 32 + n) / 32 = major := by omega
    have hinf : (major * 32 + n) % 32 = n := by omega
    simp [decodeHead, hib, hmaj, hinf, h24]
  · by_cases h256 : n < 256
    · refine ⟨[major * 32 + 24, n], by simp [h24, h256], ?_⟩
      have hib : major * 32 + 24 < 256 := by omega
      have hmaj : (major * 32 + 24) / 32 = major := by omega
      have hinf : (major * 32 + 24) % 32 = 24 := by omega
      have hn24 : 24 ≤ n := by omega
      simp [decodeHead, hib, hmaj, hinf, h256, hn24]
    · by_cases h65536 : n < 65536
      · refine ⟨(major * 32 + 25) :: encodeU16 n, by simp [h24, h256, h65536], ?_⟩
        have hib : major * 32 + 25 < 256 := by omega
        have hmaj : (major * 32 + 25) / 32 = major := by omega
        have hinf : (major * 32 + 25) % 32 = 25 := by omega
        have hb1 : n / 256 < 256 := by omega
        have hb0 : n % 256 < 256 := by omega
        have hge : 256 ≤ decodeU16 (n / 256) (n % 256) := by
          rw [decodeU16_encodeU16]; omega
        simp [decodeHead, encodeU16, hib, hmaj, hinf, hb1, hb0, hge, decodeU16_encodeU16, h256]
      · by_cases h32 : n < 4294967296
        · refine ⟨(major * 32 + 26) :: encodeU32 n, by simp [h24, h256, h65536, h32], ?_⟩
          have hib : major * 32 + 26 < 256 := by omega
          have hmaj : (major * 32 + 26) / 32 = major := by omega
          have hinf : (major * 32 + 26) % 32 = 26 := by omega
          have hb3 : (n / 65536) / 256 < 256 := by omega
          have hb2 : (n / 65536) % 256 < 256 := by omega
          have hb1 : (n % 65536) / 256 < 256 := by omega
          have hb0 : (n % 65536) % 256 < 256 := by omega
          have hge : 65536 ≤
              decodeU32 ((n / 65536) / 256) ((n / 65536) % 256)
                ((n % 65536) / 256) ((n % 65536) % 256) := by
            rw [decodeU32_encodeU32]; omega
          simp [decodeHead, encodeU32, encodeU16, hib, hmaj, hinf,
            hb3, hb2, hb1, hb0, hge, decodeU32_encodeU32, h65536]
        · refine ⟨(major * 32 + 27) :: encodeU64 n, by simp [h24, h256, h65536, h32, hn], ?_⟩
          have hib : major * 32 + 27 < 256 := by omega
          have hmaj : (major * 32 + 27) / 32 = major := by omega
          have hinf : (major * 32 + 27) % 32 = 27 := by omega
          have hb7 : ((n / 4294967296) / 65536) / 256 < 256 := by omega
          have hb6 : ((n / 4294967296) / 65536) % 256 < 256 := by omega
          have hb5 : ((n / 4294967296) % 65536) / 256 < 256 := by omega
          have hb4 : ((n / 4294967296) % 65536) % 256 < 256 := by omega
          have hb3 : ((n % 4294967296) / 65536) / 256 < 256 := by omega
          have hb2 : ((n % 4294967296) / 65536) % 256 < 256 := by omega
          have hb1 : ((n % 4294967296) % 65536) / 256 < 256 := by omega
          have hb0 : ((n % 4294967296) % 65536) % 256 < 256 := by omega
          have hge : 4294967296 ≤
              decodeU64
                (((n / 4294967296) / 65536) / 256) (((n / 4294967296) / 65536) % 256)
                (((n / 4294967296) % 65536) / 256) (((n / 4294967296) % 65536) % 256)
                (((n % 4294967296) / 65536) / 256) (((n % 4294967296) / 65536) % 256)
                (((n % 4294967296) % 65536) / 256) (((n % 4294967296) % 65536) % 256) := by
            rw [decodeU64_encodeU64]; omega
          simp [decodeHead, encodeU64, encodeU32, encodeU16, hib, hmaj, hinf,
            hb7, hb6, hb5, hb4, hb3, hb2, hb1, hb0, hge, decodeU64_encodeU64, h32]

/--
  Canonical uniqueness of `decodeHead`: any byte sequence accepted by `decodeHead`
  must have `major < 8`, `n < 2^64`, and equals `hdr ++ tail` for the unique
  shortest encoding `hdr` produced by `encodeHead major n`.
-/
theorem decodeHead_canonical_unique (bytes : List Nat) (major n : Nat) (tail : List Nat)
    (h : decodeHead bytes = some (major, n, tail)) :
    major < 8 ∧ n < 2 ^ 64 ∧ ∃ hdr, encodeHead major n = some hdr ∧ bytes = hdr ++ tail := by
  cases bytes with
  | nil => simp [decodeHead] at h
  | cons ib rest =>
      unfold decodeHead at h
      by_cases hib : ib < 256
      · simp only [hib, ↓reduceIte] at h
        have hmaj : ib / 32 < 8 := by omega
        by_cases hlt24 : ib % 32 < 24
        · simp only [hlt24, ↓reduceIte, Option.some.injEq, Prod.mk.injEq] at h
          rcases h with ⟨rfl, rfl, rfl⟩
          have hn64 : ib % 32 < 2 ^ 64 := by omega
          refine ⟨hmaj, hn64, [ib], ?_, rfl⟩
          have hib_eq : (ib / 32) * 32 + (ib % 32) = ib := by omega
          simp [encodeHead, hmaj, hlt24, hib_eq]
        · simp only [hlt24, ↓reduceIte] at h
          by_cases h24 : ib % 32 = 24
          · simp only [h24, ↓reduceIte] at h
            cases rest with
            | nil => simp at h
            | cons b0 t =>
                by_cases hc : b0 < 256 ∧ 24 ≤ b0
                · simp only [hc, ↓reduceIte, Option.some.injEq, Prod.mk.injEq] at h
                  have hn24 : ¬(b0 < 24) := by omega
                  have hn256 : b0 < 256 := hc.1
                  have hn64 : b0 < 2 ^ 64 := by omega
                  have hib_eq : (ib / 32) * 32 + 24 = ib := by omega
                  rcases h with ⟨rfl, rfl, rfl⟩
                  refine ⟨hmaj, hn64, [(ib / 32) * 32 + 24, n], ?_, ?_⟩
                  · simp [encodeHead, hmaj, hn24, hn256]
                  · simp [hib_eq]
                · simp [hc] at h
          · simp only [h24, ↓reduceIte] at h
            by_cases h25 : ib % 32 = 25
            · simp only [h25, ↓reduceIte] at h
              cases rest with
              | nil => simp at h
              | cons b1 r1 =>
                  cases r1 with
                  | nil => simp at h
                  | cons b0 t =>
                      by_cases hc : b1 < 256 ∧ b0 < 256 ∧ 256 ≤ decodeU16 b1 b0
                      · simp only [hc, ↓reduceIte, Option.some.injEq, Prod.mk.injEq] at h
                        rcases h with ⟨rfl, rfl, rfl⟩
                        have hlt : decodeU16 b1 b0 < 65536 := by
                          unfold decodeU16; omega
                        have hnot24 : ¬(decodeU16 b1 b0 < 24) := by omega
                        have hnot256 : ¬(decodeU16 b1 b0 < 256) := by omega
                        have hn64 : decodeU16 b1 b0 < 2 ^ 64 := by omega
                        refine ⟨hmaj, hn64, ((ib / 32) * 32 + 25) :: encodeU16 (decodeU16 b1 b0), ?_, ?_⟩
                        · simp [encodeHead, hmaj, hnot24, hnot256, hlt]
                        · rw [encodeU16_decodeU16 hc.1 hc.2.1]
                          have hib_eq : (ib / 32) * 32 + 25 = ib := by omega
                          simp [hib_eq]
                      · simp [hc] at h
            · simp only [h25, ↓reduceIte] at h
              by_cases h26 : ib % 32 = 26
              · simp only [h26, ↓reduceIte] at h
                match rest with
                | b3 :: b2 :: b1 :: b0 :: t =>
                    by_cases hc : b3 < 256 ∧ b2 < 256 ∧ b1 < 256 ∧ b0 < 256 ∧
                        65536 ≤ decodeU32 b3 b2 b1 b0
                    · simp only [hc, ↓reduceIte, Option.some.injEq, Prod.mk.injEq] at h
                      rcases h with ⟨rfl, rfl, rfl⟩
                      have hlt : decodeU32 b3 b2 b1 b0 < 4294967296 := by
                        unfold decodeU32 decodeU16; omega
                      have hnot24 : ¬(decodeU32 b3 b2 b1 b0 < 24) := by omega
                      have hnot256 : ¬(decodeU32 b3 b2 b1 b0 < 256) := by omega
                      have hnot65536 : ¬(decodeU32 b3 b2 b1 b0 < 65536) := by omega
                      have hn64 : decodeU32 b3 b2 b1 b0 < 2 ^ 64 := by omega
                      refine ⟨hmaj, hn64,
                        ((ib / 32) * 32 + 26) :: encodeU32 (decodeU32 b3 b2 b1 b0), ?_, ?_⟩
                      · simp [encodeHead, hmaj, hnot24, hnot256, hnot65536, hlt]
                      · rw [encodeU32_decodeU32 hc.1 hc.2.1 hc.2.2.1 hc.2.2.2.1]
                        have hib_eq : (ib / 32) * 32 + 26 = ib := by omega
                        simp [hib_eq]
                    · simp [hc] at h
                | [] | [_] | [_, _] | [_, _, _] => simp at h
              · simp only [h26, ↓reduceIte] at h
                by_cases h27 : ib % 32 = 27
                · simp only [h27, ↓reduceIte] at h
                  match rest with
                  | b7 :: b6 :: b5 :: b4 :: b3 :: b2 :: b1 :: b0 :: t =>
                      by_cases hc : b7 < 256 ∧ b6 < 256 ∧ b5 < 256 ∧ b4 < 256 ∧
                          b3 < 256 ∧ b2 < 256 ∧ b1 < 256 ∧ b0 < 256 ∧
                          4294967296 ≤ decodeU64 b7 b6 b5 b4 b3 b2 b1 b0
                      · simp only [hc, ↓reduceIte, Option.some.injEq, Prod.mk.injEq] at h
                        rcases h with ⟨rfl, rfl, rfl⟩
                        have hn64 : decodeU64 b7 b6 b5 b4 b3 b2 b1 b0 < 2 ^ 64 := by
                          unfold decodeU64 decodeU32 decodeU16
                          omega
                        have hnot24 : ¬(decodeU64 b7 b6 b5 b4 b3 b2 b1 b0 < 24) := by omega
                        have hnot256 : ¬(decodeU64 b7 b6 b5 b4 b3 b2 b1 b0 < 256) := by omega
                        have hnot65536 : ¬(decodeU64 b7 b6 b5 b4 b3 b2 b1 b0 < 65536) := by omega
                        have hnot32 : ¬(decodeU64 b7 b6 b5 b4 b3 b2 b1 b0 < 4294967296) := by omega
                        refine ⟨hmaj, hn64,
                          ((ib / 32) * 32 + 27) :: encodeU64 (decodeU64 b7 b6 b5 b4 b3 b2 b1 b0), ?_, ?_⟩
                        · simp [encodeHead, hmaj, hnot24, hnot256, hnot65536, hnot32, hn64]
                        · rw [encodeU64_decodeU64 hc.1 hc.2.1 hc.2.2.1 hc.2.2.2.1
                            hc.2.2.2.2.1 hc.2.2.2.2.2.1 hc.2.2.2.2.2.2.1 hc.2.2.2.2.2.2.2.1]
                          have hib_eq : (ib / 32) * 32 + 27 = ib := by omega
                          simp [hib_eq]
                      · simp [hc] at h
                  | [] | [_] | [_, _] | [_, _, _] | [_, _, _, _]
                  | [_, _, _, _, _] | [_, _, _, _, _, _] | [_, _, _, _, _, _, _] => simp at h
                · simp [h27] at h
      · simp [hib] at h

/-- Non-shortest 1-byte argument encoding (`info = 24` for `b0 < 24`) is always rejected. -/
theorem decodeHead_rejects_non_shortest_24 (major b0 : Nat) (tail : List Nat)
    (hm : major < 8) (hb : b0 < 24) :
    decodeHead ((major * 32 + 24) :: b0 :: tail) = none := by
  have hib : major * 32 + 24 < 256 := by omega
  have hinf : (major * 32 + 24) % 32 = 24 := by omega
  have hnot : ¬(24 ≤ b0) := by omega
  simp [decodeHead, hib, hinf, hnot]

/-- Indefinite length (`info = 31`) and reserved additional info (`28..30`) are always rejected. -/
theorem decodeHead_rejects_indefinite_and_reserved (major info : Nat) (tail : List Nat)
    (hm : major < 8) (hi : 28 ≤ info ∧ info < 32) :
    decodeHead ((major * 32 + info) :: tail) = none := by
  have hib : major * 32 + info < 256 := by omega
  have hinf : (major * 32 + info) % 32 = info := by omega
  have h0 : ¬(info < 24) := by omega
  have h1 : info ≠ 24 := by omega
  have h2 : info ≠ 25 := by omega
  have h3 : info ≠ 26 := by omega
  have h4 : info ≠ 27 := by omega
  simp [decodeHead, hib, hinf, h0, h1, h2, h3, h4]

-- ============================================================================
-- 2. Depth-Bounded CBOR Decoder Finite Termination (DEFAULT_MAX_CBOR_DEPTH = 256)
-- ============================================================================

/-- Maximum container nesting depth matching `DEFAULT_MAX_CBOR_DEPTH` in `src/cbor.rs`. -/
def maxCborDepth : Nat := 256

/-- Abstract stream tokens representing a validated RFC 8949 subset CBOR stream. -/
inductive CborToken where
  | scalar
  | arr (len : Nat)
  | map (len : Nat)
  deriving DecidableEq, Repr

/-- Decoded CBOR container tree model. -/
inductive CborNode where
  | scalar
  | array (items : List CborNode)
  | map (entries : List (CborNode × CborNode))
  deriving Repr

mutual
  /-- Container nesting depth of a `CborNode` (`0` for scalar leaves). -/
  def CborNode.depth : CborNode → Nat
    | .scalar => 0
    | .array items => 1 + listDepth items
    | .map entries => 1 + pairListDepth entries

  def listDepth : List CborNode → Nat
    | [] => 0
    | x :: xs => max x.depth (listDepth xs)

  def pairListDepth : List (CborNode × CborNode) → Nat
    | [] => 0
    | (_, v) :: xs => max v.depth (pairListDepth xs)
end

mutual
  /--
    Fuel-bounded CBOR decoder mirroring `CborDecoder::parse_item(depth)` in `src/cbor.rs`:
    each `arr`/`map` consumes 1 unit of remaining container depth `fuel` (`fuel + 1 → fuel`),
    and entering a container at `fuel = 0` (depth `257`) immediately rejects with `none`.
  -/
  def decodeCborFuel : Nat → List CborToken → Option (CborNode × List CborToken)
    | _, [] => none
    | _, .scalar :: rest => some (.scalar, rest)
    | 0, .arr _ :: _ => none
    | 0, .map _ :: _ => none
    | fuel + 1, .arr len :: rest =>
        match decodeArrayFuel fuel len rest with
        | none => none
        | some (items, rem) => some (.array items, rem)
    | fuel + 1, .map len :: rest =>
        match decodeMapFuel fuel len rest with
        | none => none
        | some (entries, rem) => some (.map entries, rem)

  def decodeArrayFuel : Nat → Nat → List CborToken → Option (List CborNode × List CborToken)
    | _, 0, rest => some ([], rest)
    | fuel, n + 1, rest =>
        match decodeCborFuel fuel rest with
        | none => none
        | some (head, rem1) =>
            match decodeArrayFuel fuel n rem1 with
            | none => none
            | some (tail, rem2) => some (head :: tail, rem2)

  def decodeMapFuel :
      Nat → Nat → List CborToken → Option (List (CborNode × CborNode) × List CborToken)
    | _, 0, rest => some ([], rest)
    | fuel, n + 1, .scalar :: rest =>
        match decodeCborFuel fuel rest with
        | none => none
        | some (val, rem1) =>
            match decodeMapFuel fuel n rem1 with
            | none => none
            | some (tail, rem2) => some ((.scalar, val) :: tail, rem2)
    | _, _ + 1, _ => none
end

/-- Entering any CBOR container when remaining depth budget is `0` (depth `257`) rejects. -/
theorem decodeCborFuel_zero_container_rejects (len : Nat) (rest : List CborToken) :
    decodeCborFuel 0 (.arr len :: rest) = none ∧
    decodeCborFuel 0 (.map len :: rest) = none := by
  simp [decodeCborFuel]

mutual
  theorem decodeCborFuel_depth_le (fuel : Nat) (tokens : List CborToken)
      (node : CborNode) (rem : List CborToken)
      (h : decodeCborFuel fuel tokens = some (node, rem)) :
      node.depth ≤ fuel := by
    cases fuel with
    | zero =>
        cases tokens with
        | nil => simp [decodeCborFuel] at h
        | cons tok rest =>
            cases tok with
            | scalar =>
                simp only [decodeCborFuel, Option.some.injEq, Prod.mk.injEq] at h
                rcases h with ⟨rfl, _⟩
                simp [CborNode.depth]
            | arr _ => simp [decodeCborFuel] at h
            | map _ => simp [decodeCborFuel] at h
    | succ k =>
        cases tokens with
        | nil => simp [decodeCborFuel] at h
        | cons tok rest =>
            cases tok with
            | scalar =>
                simp only [decodeCborFuel, Option.some.injEq, Prod.mk.injEq] at h
                rcases h with ⟨rfl, _⟩
                simp [CborNode.depth]
            | arr len =>
                unfold decodeCborFuel at h
                cases ha : decodeArrayFuel k len rest with
                | none => simp [ha] at h
                | some res =>
                    rcases res with ⟨items, r⟩
                    simp only [ha, Option.some.injEq, Prod.mk.injEq] at h
                    rcases h with ⟨rfl, _⟩
                    have hd := decodeArrayFuel_depth_le k len rest items r ha
                    simp only [CborNode.depth]
                    omega
            | map len =>
                unfold decodeCborFuel at h
                cases hm : decodeMapFuel k len rest with
                | none => simp [hm] at h
                | some res =>
                    rcases res with ⟨entries, r⟩
                    simp only [hm, Option.some.injEq, Prod.mk.injEq] at h
                    rcases h with ⟨rfl, _⟩
                    have hd := decodeMapFuel_depth_le k len rest entries r hm
                    simp only [CborNode.depth]
                    omega

  theorem decodeArrayFuel_depth_le (fuel len : Nat) (tokens : List CborToken)
      (items : List CborNode) (rem : List CborToken)
      (h : decodeArrayFuel fuel len tokens = some (items, rem)) :
      listDepth items ≤ fuel := by
    cases len with
    | zero =>
        simp only [decodeArrayFuel, Option.some.injEq, Prod.mk.injEq] at h
        rcases h with ⟨rfl, _⟩
        simp [listDepth]
    | succ n =>
        unfold decodeArrayFuel at h
        cases h1 : decodeCborFuel fuel tokens with
        | none => simp [h1] at h
        | some res1 =>
            rcases res1 with ⟨hd, r1⟩
            simp only [h1] at h
            cases h2 : decodeArrayFuel fuel n r1 with
            | none => simp [h2] at h
            | some res2 =>
                rcases res2 with ⟨tl, r2⟩
                simp only [h2, Option.some.injEq, Prod.mk.injEq] at h
                rcases h with ⟨rfl, _⟩
                have d1 := decodeCborFuel_depth_le fuel tokens hd r1 h1
                have d2 := decodeArrayFuel_depth_le fuel n r1 tl r2 h2
                simp only [listDepth]
                omega

  theorem decodeMapFuel_depth_le (fuel len : Nat) (tokens : List CborToken)
      (entries : List (CborNode × CborNode)) (rem : List CborToken)
      (h : decodeMapFuel fuel len tokens = some (entries, rem)) :
      pairListDepth entries ≤ fuel := by
    cases len with
    | zero =>
        simp only [decodeMapFuel, Option.some.injEq, Prod.mk.injEq] at h
        rcases h with ⟨rfl, _⟩
        simp [pairListDepth]
    | succ n =>
        cases tokens with
        | nil => simp [decodeMapFuel] at h
        | cons keyTok rest =>
            cases keyTok with
            | scalar =>
                unfold decodeMapFuel at h
                cases h1 : decodeCborFuel fuel rest with
                | none => simp [h1] at h
                | some res1 =>
                    rcases res1 with ⟨val, r1⟩
                    simp only [h1] at h
                    cases h2 : decodeMapFuel fuel n r1 with
                    | none => simp [h2] at h
                    | some res2 =>
                        rcases res2 with ⟨tl, r2⟩
                        simp only [h2, Option.some.injEq, Prod.mk.injEq] at h
                        rcases h with ⟨rfl, _⟩
                        have d1 := decodeCborFuel_depth_le fuel rest val r1 h1
                        have d2 := decodeMapFuel_depth_le fuel n r1 tl r2 h2
                        simp only [pairListDepth]
                        omega
            | arr _ => simp [decodeMapFuel] at h
            | map _ => simp [decodeMapFuel] at h
end

/-- Under `maxCborDepth = 256`, decoding terminates and bounds container depth by `256`. -/
theorem cbor_depth_256_bounded (tokens : List CborToken) (node : CborNode) (rem : List CborToken)
    (h : decodeCborFuel maxCborDepth tokens = some (node, rem)) :
    node.depth ≤ 256 :=
  decodeCborFuel_depth_le maxCborDepth tokens node rem h

/-- `k` nested 1-element arrays enclosing a scalar leaf. -/
def nestArr : Nat → List CborToken
  | 0 => [.scalar]
  | k + 1 => .arr 1 :: nestArr k

private theorem nestArr_accepts :
    ∀ k, (decodeCborFuel k (nestArr k)).isSome = true
  | 0 => rfl
  | k + 1 => by
      have ih := nestArr_accepts k
      cases h : decodeCborFuel k (nestArr k) with
      | none => simp [h] at ih
      | some res =>
          rcases res with ⟨node, rem⟩
          simp [nestArr, decodeCborFuel, decodeArrayFuel, h]

private theorem nestArr_overflow_rejects :
    ∀ k, decodeCborFuel k (nestArr (k + 1)) = none
  | 0 => rfl
  | k + 1 => by
      have ih : decodeCborFuel k (.arr 1 :: nestArr k) = none := nestArr_overflow_rejects k
      simp [nestArr, decodeCborFuel, decodeArrayFuel, ih]

/-- Concrete boundary check: 256 nested singleton arrays succeed, while 257 fail. -/
theorem cbor_depth_boundary_verified :
    (decodeCborFuel maxCborDepth (nestArr 256)).isSome = true ∧
    decodeCborFuel maxCborDepth (nestArr 257) = none :=
  ⟨nestArr_accepts 256, nestArr_overflow_rejects 256⟩

/-! ## Recursion-free decoder for peg-hs parse results (Emet ADR 0068)

The decoder keeps the partially decoded containers on an explicit stack and reads one
token per step. `runFrames` is defined by structural recursion on the token list, without
`partial` and without fuel, so Lean accepting the definition proves that it terminates on
every input. -/

/-- A partially decoded container on the explicit stack.
`remaining` counts the items (or entries) still to be read and is always positive. -/
inductive Frame where
  /-- An array waiting for `remaining` more items; `acc` holds the items read so far, reversed. -/
  | arr (remaining : Nat) (acc : List CborNode)
  /-- A map waiting for the key of its next entry (keys are scalars, as in `decodeMapFuel`). -/
  | mapKey (remaining : Nat) (acc : List (CborNode × CborNode))
  /-- A map whose next key has been read, waiting for the value. -/
  | mapVal (remaining : Nat) (acc : List (CborNode × CborNode))
  deriving Repr

/-- Hands a finished node to the top frame. Returns `.inl node` when the stack is empty
(the root is finished) and `.inr frames` otherwise. Recursion is on the stack. -/
def deliver : CborNode → List Frame → Option (CborNode ⊕ List Frame)
  | n, [] => some (.inl n)
  | n, .arr 1 acc :: fs => deliver (.array (n :: acc).reverse) fs
  | n, .arr (k + 2) acc :: fs => some (.inr (.arr (k + 1) (n :: acc) :: fs))
  | n, .mapVal 1 acc :: fs => deliver (.map ((.scalar, n) :: acc).reverse) fs
  | n, .mapVal (k + 2) acc :: fs => some (.inr (.mapKey (k + 1) ((.scalar, n) :: acc) :: fs))
  | _, _ => none

/-- One step: reads one token against the current stack. -/
def step : List Frame → CborToken → Option (CborNode ⊕ List Frame)
  | .mapKey k acc :: fs, .scalar => some (.inr (.mapVal k acc :: fs))
  | .mapKey _ _ :: _, _ => none
  | fs, .scalar => deliver .scalar fs
  | fs, .arr 0 => deliver (.array []) fs
  | fs, .arr (k + 1) => some (.inr (.arr (k + 1) [] :: fs))
  | fs, .map 0 => deliver (.map []) fs
  | fs, .map (k + 1) => some (.inr (.mapKey (k + 1) [] :: fs))

/-- Runs `step` over the tokens until the root node is finished. -/
def runFrames : List Frame → List CborToken → Option (CborNode × List CborToken)
  | _, [] => none
  | fs, t :: rest =>
      match step fs t with
      | none => none
      | some (.inl n) => some (n, rest)
      | some (.inr fs') => runFrames fs' rest

/-- The recursion-free decoder: no depth limit, no fuel. -/
def decodeUnbounded (tokens : List CborToken) : Option (CborNode × List CborToken) :=
  runFrames [] tokens

/-- The stack after reading a whole prefix without finishing the root (`none` if a step
rejects or finishes the root). -/
def stackAfter : List Frame → List CborToken → Option (List Frame)
  | fs, [] => some fs
  | fs, t :: rest =>
      match step fs t with
      | some (.inr fs') => stackAfter fs' rest
      | _ => none

/-! ### Helper lemmas for the recursion-free decoder -/

/-- Continues a run of `runFrames` after one step result. -/
private def resume : Option (CborNode ⊕ List Frame) → List CborToken →
    Option (CborNode × List CborToken)
  | none, _ => none
  | some (.inl n), rest => some (n, rest)
  | some (.inr fs), rest => runFrames fs rest

private theorem resume_inr (fs : List Frame) (rest : List CborToken) :
    resume (some (.inr fs)) rest = runFrames fs rest := rfl

private theorem runFrames_cons (fs : List Frame) (t : CborToken) (rest : List CborToken) :
    runFrames fs (t :: rest) = resume (step fs t) rest := by
  cases h : step fs t with
  | none => simp [runFrames, resume, h]
  | some r => cases r <;> simp [runFrames, resume, h]

/-- The top of the stack is not waiting for a map key, so the next token starts an item. -/
private def NotKey : List Frame → Prop
  | .mapKey _ _ :: _ => False
  | _ => True

private theorem step_of_notKey (fs : List Frame) (h : NotKey fs) :
    step fs .scalar = deliver .scalar fs ∧
    step fs (.arr 0) = deliver (.array []) fs ∧
    (∀ k, step fs (.arr (k + 1)) = some (.inr (.arr (k + 1) [] :: fs))) ∧
    step fs (.map 0) = deliver (.map []) fs ∧
    (∀ k, step fs (.map (k + 1)) = some (.inr (.mapKey (k + 1) [] :: fs))) := by
  match fs, h with
  | [], _ => exact ⟨rfl, rfl, fun _ => rfl, rfl, fun _ => rfl⟩
  | .arr _ _ :: _, _ => exact ⟨rfl, rfl, fun _ => rfl, rfl, fun _ => rfl⟩
  | .mapVal _ _ :: _, _ => exact ⟨rfl, rfl, fun _ => rfl, rfl, fun _ => rfl⟩
  | .mapKey _ _ :: _, h => exact h.elim

private theorem deliver_length (n : CborNode) :
    ∀ (fs fs' : List Frame), deliver n fs = some (.inr fs') → fs'.length ≤ fs.length
  | [], fs', h => by simp [deliver] at h
  | .arr 0 _ :: _, fs', h => by simp [deliver] at h
  | .arr 1 acc :: fs, fs', h => by
      have := deliver_length (.array (n :: acc).reverse) fs fs' h
      simp only [List.length_cons]
      omega
  | .arr (k + 2) acc :: fs, fs', h => by
      simp only [deliver, Option.some.injEq, Sum.inr.injEq] at h
      subst h
      simp
  | .mapKey _ _ :: _, fs', h => by simp [deliver] at h
  | .mapVal 0 _ :: _, fs', h => by simp [deliver] at h
  | .mapVal 1 acc :: fs, fs', h => by
      have := deliver_length (CborNode.map ((CborNode.scalar, n) :: acc).reverse) fs fs' h
      simp only [List.length_cons]
      omega
  | .mapVal (k + 2) acc :: fs, fs', h => by
      simp only [deliver, Option.some.injEq, Sum.inr.injEq] at h
      subst h
      simp

private theorem runFrames_consumes :
    ∀ (fs : List Frame) (tokens : List CborToken) (node : CborNode) (rem : List CborToken),
      runFrames fs tokens = some (node, rem) → ∃ k, 0 < k ∧ rem = tokens.drop k
  | _, [], _, _, h => by simp [runFrames] at h
  | fs, t :: rest, node, rem, h => by
      rw [runFrames_cons] at h
      cases hs : step fs t with
      | none => simp [hs, resume] at h
      | some r =>
          cases r with
          | inl n =>
              simp only [hs, resume, Option.some.injEq, Prod.mk.injEq] at h
              exact ⟨1, Nat.one_pos, by simp [h.2]⟩
          | inr fs' =>
              simp only [hs, resume] at h
              obtain ⟨k, _, hr⟩ := runFrames_consumes fs' rest node rem h
              exact ⟨k + 1, Nat.succ_pos k, by simp [hr]⟩

/- Fuel-bounded decoding of an item on top of any stack whose top is not waiting for a key
is replayed by `runFrames`, which then hands the item to `deliver`. -/
mutual
  private theorem fuel_item_runFrames (fuel : Nat) (tokens : List CborToken)
      (node : CborNode) (rem : List CborToken)
      (h : decodeCborFuel fuel tokens = some (node, rem)) (fs : List Frame) (hk : NotKey fs) :
      runFrames fs tokens = resume (deliver node fs) rem := by
    have hs := step_of_notKey fs hk
    cases fuel with
    | zero =>
        cases tokens with
        | nil => simp [decodeCborFuel] at h
        | cons tok rest =>
            cases tok with
            | scalar =>
                simp only [decodeCborFuel, Option.some.injEq, Prod.mk.injEq] at h
                rcases h with ⟨rfl, rfl⟩
                rw [runFrames_cons, hs.1]
            | arr _ => simp [decodeCborFuel] at h
            | map _ => simp [decodeCborFuel] at h
    | succ k =>
        cases tokens with
        | nil => simp [decodeCborFuel] at h
        | cons tok rest =>
            cases tok with
            | scalar =>
                simp only [decodeCborFuel, Option.some.injEq, Prod.mk.injEq] at h
                rcases h with ⟨rfl, rfl⟩
                rw [runFrames_cons, hs.1]
            | arr len =>
                unfold decodeCborFuel at h
                cases ha : decodeArrayFuel k len rest with
                | none => simp [ha] at h
                | some res =>
                    rcases res with ⟨items, r⟩
                    simp only [ha, Option.some.injEq, Prod.mk.injEq] at h
                    rcases h with ⟨rfl, rfl⟩
                    cases len with
                    | zero =>
                        simp only [decodeArrayFuel, Option.some.injEq, Prod.mk.injEq] at ha
                        rcases ha with ⟨rfl, rfl⟩
                        rw [runFrames_cons, hs.2.1]
                    | succ m =>
                        rw [runFrames_cons, hs.2.2.1 m]
                        have e := fuel_array_runFrames k (m + 1) rest items _ ha
                          (Nat.succ_pos m) [] fs
                        simpa [resume] using e
            | map len =>
                unfold decodeCborFuel at h
                cases hm : decodeMapFuel k len rest with
                | none => simp [hm] at h
                | some res =>
                    rcases res with ⟨entries, r⟩
                    simp only [hm, Option.some.injEq, Prod.mk.injEq] at h
                    rcases h with ⟨rfl, rfl⟩
                    cases len with
                    | zero =>
                        simp only [decodeMapFuel, Option.some.injEq, Prod.mk.injEq] at hm
                        rcases hm with ⟨rfl, rfl⟩
                        rw [runFrames_cons, hs.2.2.2.1]
                    | succ m =>
                        rw [runFrames_cons, hs.2.2.2.2 m]
                        have e := fuel_map_runFrames k (m + 1) rest entries _ hm
                          (Nat.succ_pos m) [] fs
                        simpa [resume] using e

  private theorem fuel_array_runFrames (fuel n : Nat) (tokens : List CborToken)
      (items : List CborNode) (rem : List CborToken)
      (h : decodeArrayFuel fuel n tokens = some (items, rem)) (hn : 0 < n)
      (acc : List CborNode) (fs : List Frame) :
      runFrames (.arr n acc :: fs) tokens =
        resume (deliver (.array (acc.reverse ++ items)) fs) rem := by
    cases n with
    | zero => exact absurd hn (Nat.lt_irrefl 0)
    | succ n' =>
        unfold decodeArrayFuel at h
        cases h1 : decodeCborFuel fuel tokens with
        | none => simp [h1] at h
        | some res1 =>
            rcases res1 with ⟨hd, r1⟩
            simp only [h1] at h
            cases h2 : decodeArrayFuel fuel n' r1 with
            | none => simp [h2] at h
            | some res2 =>
                rcases res2 with ⟨tl, r2⟩
                simp only [h2, Option.some.injEq, Prod.mk.injEq] at h
                rcases h with ⟨rfl, rfl⟩
                rw [fuel_item_runFrames fuel tokens hd r1 h1 (.arr (n' + 1) acc :: fs) trivial]
                cases n' with
                | zero =>
                    simp only [decodeArrayFuel, Option.some.injEq, Prod.mk.injEq] at h2
                    rcases h2 with ⟨rfl, rfl⟩
                    simp [deliver]
                | succ j =>
                    have e := fuel_array_runFrames fuel (j + 1) r1 tl r2 h2 (Nat.succ_pos j)
                      (hd :: acc) fs
                    simp only [deliver, resume_inr]
                    rw [e]
                    simp

  private theorem fuel_map_runFrames (fuel n : Nat) (tokens : List CborToken)
      (entries : List (CborNode × CborNode)) (rem : List CborToken)
      (h : decodeMapFuel fuel n tokens = some (entries, rem)) (hn : 0 < n)
      (acc : List (CborNode × CborNode)) (fs : List Frame) :
      runFrames (.mapKey n acc :: fs) tokens =
        resume (deliver (.map (acc.reverse ++ entries)) fs) rem := by
    cases n with
    | zero => exact absurd hn (Nat.lt_irrefl 0)
    | succ n' =>
        cases tokens with
        | nil => simp [decodeMapFuel] at h
        | cons keyTok rest =>
            cases keyTok with
            | arr _ => simp [decodeMapFuel] at h
            | map _ => simp [decodeMapFuel] at h
            | scalar =>
                unfold decodeMapFuel at h
                cases h1 : decodeCborFuel fuel rest with
                | none => simp [h1] at h
                | some res1 =>
                    rcases res1 with ⟨val, r1⟩
                    simp only [h1] at h
                    cases h2 : decodeMapFuel fuel n' r1 with
                    | none => simp [h2] at h
                    | some res2 =>
                        rcases res2 with ⟨tl, r2⟩
                        simp only [h2, Option.some.injEq, Prod.mk.injEq] at h
                        rcases h with ⟨rfl, rfl⟩
                        rw [runFrames_cons]
                        show runFrames (.mapVal (n' + 1) acc :: fs) rest = _
                        rw [fuel_item_runFrames fuel rest val r1 h1
                          (.mapVal (n' + 1) acc :: fs) trivial]
                        cases n' with
                        | zero =>
                            simp only [decodeMapFuel, Option.some.injEq, Prod.mk.injEq] at h2
                            rcases h2 with ⟨rfl, rfl⟩
                            simp [deliver]
                        | succ j =>
                            have e := fuel_map_runFrames fuel (j + 1) r1 tl r2 h2
                              (Nat.succ_pos j) ((.scalar, val) :: acc) fs
                            simp only [deliver, resume_inr]
                            rw [e]
                            simp
end

/-- What `runFrames` must have read when it succeeds from a stack whose top is not waiting
for a key: one whole item, which the fuel decoder reads with any fuel at least its depth. -/
private def ItemRun (tokens : List CborToken) : Prop :=
  ∀ (fs : List Frame) (r : CborNode × List CborToken), NotKey fs →
    runFrames fs tokens = some r →
    ∃ node rem, rem.length < tokens.length ∧
      (∀ g, node.depth ≤ g → decodeCborFuel g tokens = some (node, rem)) ∧
      runFrames fs tokens = resume (deliver node fs) rem

/-- The array counterpart of `ItemRun`: `runFrames` reads the remaining `n` items. -/
private def ArrayRun (tokens : List CborToken) : Prop :=
  ∀ (n : Nat) (acc : List CborNode) (fs : List Frame) (r : CborNode × List CborToken), 0 < n →
    runFrames (.arr n acc :: fs) tokens = some r →
    ∃ items rem, rem.length < tokens.length ∧
      (∀ g, listDepth items ≤ g → decodeArrayFuel g n tokens = some (items, rem)) ∧
      runFrames (.arr n acc :: fs) tokens =
        resume (deliver (.array (acc.reverse ++ items)) fs) rem

/-- The map counterpart of `ItemRun`: `runFrames` reads the remaining `n` entries. -/
private def MapRun (tokens : List CborToken) : Prop :=
  ∀ (n : Nat) (acc : List (CborNode × CborNode)) (fs : List Frame)
    (r : CborNode × List CborToken), 0 < n →
    runFrames (.mapKey n acc :: fs) tokens = some r →
    ∃ entries rem, rem.length < tokens.length ∧
      (∀ g, pairListDepth entries ≤ g → decodeMapFuel g n tokens = some (entries, rem)) ∧
      runFrames (.mapKey n acc :: fs) tokens =
        resume (deliver (.map (acc.reverse ++ entries)) fs) rem

private theorem itemRun_of (tokens : List CborToken)
    (harr : ∀ t rest, tokens = t :: rest → ArrayRun rest ∧ MapRun rest) :
    ItemRun tokens := by
  intro fs r hk hr
  have hs := step_of_notKey fs hk
  cases tokens with
  | nil => simp [runFrames] at hr
  | cons t rest =>
      have ⟨hA, hM⟩ := harr t rest rfl
      cases t with
      | scalar =>
          refine ⟨.scalar, rest, by simp, fun g _ => ?_, ?_⟩
          · cases g <;> simp [decodeCborFuel]
          · rw [runFrames_cons, hs.1]
      | arr len =>
          cases len with
          | zero =>
              refine ⟨.array [], rest, by simp, fun g hg => ?_, ?_⟩
              · cases g with
                | zero => simp [CborNode.depth, listDepth] at hg
                | succ g' => simp [decodeCborFuel, decodeArrayFuel]
              · rw [runFrames_cons, hs.2.1]
          | succ m =>
              rw [runFrames_cons, hs.2.2.1 m] at hr
              simp only [resume] at hr
              obtain ⟨items, rem, hl, hd, he⟩ := hA (m + 1) [] fs r (Nat.succ_pos m) hr
              refine ⟨.array items, rem, by simp; omega, fun g hg => ?_, ?_⟩
              · obtain ⟨g', rfl⟩ : ∃ g', g = g' + 1 :=
                  ⟨g - 1, by simp only [CborNode.depth] at hg; omega⟩
                have hg' : listDepth items ≤ g' := by
                  simp only [CborNode.depth] at hg
                  omega
                simp [decodeCborFuel, hd g' hg']
              · rw [runFrames_cons, hs.2.2.1 m]
                simpa [resume] using he
      | map len =>
          cases len with
          | zero =>
              refine ⟨.map [], rest, by simp, fun g hg => ?_, ?_⟩
              · cases g with
                | zero => simp [CborNode.depth, pairListDepth] at hg
                | succ g' => simp [decodeCborFuel, decodeMapFuel]
              · rw [runFrames_cons, hs.2.2.2.1]
          | succ m =>
              rw [runFrames_cons, hs.2.2.2.2 m] at hr
              simp only [resume] at hr
              obtain ⟨entries, rem, hl, hd, he⟩ := hM (m + 1) [] fs r (Nat.succ_pos m) hr
              refine ⟨.map entries, rem, by simp; omega, fun g hg => ?_, ?_⟩
              · obtain ⟨g', rfl⟩ : ∃ g', g = g' + 1 :=
                  ⟨g - 1, by simp only [CborNode.depth] at hg; omega⟩
                have hg' : pairListDepth entries ≤ g' := by
                  simp only [CborNode.depth] at hg
                  omega
                simp [decodeCborFuel, hd g' hg']
              · rw [runFrames_cons, hs.2.2.2.2 m]
                simpa [resume] using he

private theorem runs_bounded :
    ∀ (N : Nat) (tokens : List CborToken), tokens.length ≤ N →
      ItemRun tokens ∧ ArrayRun tokens ∧ MapRun tokens
  | 0, tokens, hl => by
      have : tokens = [] := List.eq_nil_of_length_eq_zero (Nat.le_zero.mp hl)
      subst this
      refine ⟨?_, ?_, ?_⟩
      · intro fs r _ hr
        simp [runFrames] at hr
      · intro n acc fs r _ hr
        simp [runFrames] at hr
      · intro n acc fs r _ hr
        simp [runFrames] at hr
  | N + 1, tokens, hl => by
      have ih := runs_bounded N
      have hItem : ItemRun tokens := by
        apply itemRun_of tokens
        intro t rest he
        subst he
        simp only [List.length_cons] at hl
        exact ⟨(ih rest (by omega)).2.1, (ih rest (by omega)).2.2⟩
      refine ⟨hItem, ?_, ?_⟩
      · intro n acc fs r hn hr
        obtain ⟨hd, r1, hl1, hd1, he1⟩ := hItem (.arr n acc :: fs) r trivial hr
        cases n with
        | zero => exact absurd hn (Nat.lt_irrefl 0)
        | succ n' =>
            cases n' with
            | zero =>
                refine ⟨[hd], r1, hl1, fun g hg => ?_, ?_⟩
                · have hg' : hd.depth ≤ g := by
                    simp only [listDepth] at hg
                    omega
                  simp [decodeArrayFuel, hd1 g hg']
                · rw [he1]
                  simp [deliver]
            | succ j =>
                have hr1 : runFrames (.arr (j + 1) (hd :: acc) :: fs) r1 = some r := by
                  rw [he1] at hr
                  simpa [deliver, resume] using hr
                obtain ⟨tl, r2, hl2, hd2, he2⟩ :=
                  (ih r1 (by omega)).2.1 (j + 1) (hd :: acc) fs r (Nat.succ_pos j) hr1
                refine ⟨hd :: tl, r2, by omega, fun g hg => ?_, ?_⟩
                · have hg1 : hd.depth ≤ g := by
                    simp only [listDepth] at hg
                    omega
                  have hg2 : listDepth tl ≤ g := by
                    simp only [listDepth] at hg
                    omega
                  unfold decodeArrayFuel; simp only [hd1 g hg1, hd2 g hg2]
                · rw [he1]
                  simp only [deliver, resume_inr]
                  rw [he2]
                  simp
      · intro n acc fs r hn hr
        cases tokens with
        | nil => simp [runFrames] at hr
        | cons t rest =>
            simp only [List.length_cons] at hl
            cases t with
            | arr _ => simp [runFrames, step] at hr
            | map _ => simp [runFrames, step] at hr
            | scalar =>
                rw [runFrames_cons] at hr
                change runFrames (.mapVal n acc :: fs) rest = some r at hr
                obtain ⟨val, r1, hl1, hd1, he1⟩ :=
                  (ih rest (by omega)).1 (.mapVal n acc :: fs) r trivial hr
                have hstep : runFrames (.mapKey n acc :: fs) (.scalar :: rest) =
                    runFrames (.mapVal n acc :: fs) rest := by
                  rw [runFrames_cons]
                  rfl
                cases n with
                | zero => exact absurd hn (Nat.lt_irrefl 0)
                | succ n' =>
                    cases n' with
                    | zero =>
                        refine ⟨[(.scalar, val)], r1, by simp; omega, fun g hg => ?_, ?_⟩
                        · have hg' : val.depth ≤ g := by
                            simp only [pairListDepth] at hg
                            omega
                          simp [decodeMapFuel, hd1 g hg']
                        · rw [hstep, he1]
                          simp [deliver]
                    | succ j =>
                        have hr1 :
                            runFrames (.mapKey (j + 1) ((.scalar, val) :: acc) :: fs) r1 =
                              some r := by
                          rw [he1] at hr
                          simpa [deliver, resume] using hr
                        obtain ⟨tl, r2, hl2, hd2, he2⟩ :=
                          (ih r1 (by omega)).2.2 (j + 1) ((.scalar, val) :: acc) fs r
                            (Nat.succ_pos j) hr1
                        refine ⟨(.scalar, val) :: tl, r2, by simp; omega, fun g hg => ?_, ?_⟩
                        · have hg1 : val.depth ≤ g := by
                            simp only [pairListDepth] at hg
                            omega
                          have hg2 : pairListDepth tl ≤ g := by
                            simp only [pairListDepth] at hg
                            omega
                          unfold decodeMapFuel; simp only [hd1 g hg1, hd2 g hg2]
                        · rw [hstep, he1]
                          simp only [deliver, resume_inr]
                          rw [he2]
                          simp

/-- ADR 0068 I9 (termination): the decoder either rejects or returns a node together with a
proper suffix of its input, so every successful call consumes at least one token. -/
theorem adr0068_i9_decodeUnbounded_consumes (tokens : List CborToken) (node : CborNode)
    (rem : List CborToken) (h : decodeUnbounded tokens = some (node, rem)) :
    ∃ k, 0 < k ∧ rem = tokens.drop k :=
  runFrames_consumes [] tokens node rem h

/-- A step pushes at most one frame. -/
theorem adr0068_i9_step_pushes_at_most_one (fs fs' : List Frame) (t : CborToken)
    (h : step fs t = some (.inr fs')) :
    fs'.length ≤ fs.length + 1 := by
  match fs, t with
  | .mapKey k acc :: fs, .scalar =>
      simp only [step, Option.some.injEq, Sum.inr.injEq] at h
      subst h
      simp only [List.length_cons]; omega
  | .mapKey _ _ :: _, .arr _ => simp [step] at h
  | .mapKey _ _ :: _, .map _ => simp [step] at h
  | [], t =>
      have hs := step_of_notKey [] trivial
      cases t with
      | scalar => rw [hs.1] at h; have := deliver_length _ _ _ h; omega
      | arr k =>
          cases k with
          | zero => rw [hs.2.1] at h; have := deliver_length _ _ _ h; omega
          | succ k =>
              rw [hs.2.2.1 k] at h
              simp only [Option.some.injEq, Sum.inr.injEq] at h
              subst h
              simp only [List.length_cons]; omega
      | map k =>
          cases k with
          | zero => rw [hs.2.2.2.1] at h; have := deliver_length _ _ _ h; omega
          | succ k =>
              rw [hs.2.2.2.2 k] at h
              simp only [Option.some.injEq, Sum.inr.injEq] at h
              subst h
              simp only [List.length_cons]; omega
  | .arr a acc :: fs, t =>
      have hs := step_of_notKey (.arr a acc :: fs) trivial
      cases t with
      | scalar => rw [hs.1] at h; have := deliver_length _ _ _ h; omega
      | arr k =>
          cases k with
          | zero => rw [hs.2.1] at h; have := deliver_length _ _ _ h; omega
          | succ k =>
              rw [hs.2.2.1 k] at h
              simp only [Option.some.injEq, Sum.inr.injEq] at h
              subst h
              simp only [List.length_cons]; omega
      | map k =>
          cases k with
          | zero => rw [hs.2.2.2.1] at h; have := deliver_length _ _ _ h; omega
          | succ k =>
              rw [hs.2.2.2.2 k] at h
              simp only [Option.some.injEq, Sum.inr.injEq] at h
              subst h
              simp only [List.length_cons]; omega
  | .mapVal a acc :: fs, t =>
      have hs := step_of_notKey (.mapVal a acc :: fs) trivial
      cases t with
      | scalar => rw [hs.1] at h; have := deliver_length _ _ _ h; omega
      | arr k =>
          cases k with
          | zero => rw [hs.2.1] at h; have := deliver_length _ _ _ h; omega
          | succ k =>
              rw [hs.2.2.1 k] at h
              simp only [Option.some.injEq, Sum.inr.injEq] at h
              subst h
              simp only [List.length_cons]; omega
      | map k =>
          cases k with
          | zero => rw [hs.2.2.2.1] at h; have := deliver_length _ _ _ h; omega
          | succ k =>
              rw [hs.2.2.2.2 k] at h
              simp only [Option.some.injEq, Sum.inr.injEq] at h
              subst h
              simp only [List.length_cons]; omega

private theorem stackAfter_length :
    ∀ (fs : List Frame) (pre : List CborToken) (fs' : List Frame),
      stackAfter fs pre = some fs' → fs'.length ≤ fs.length + pre.length
  | fs, [], fs', h => by
      simp only [stackAfter, Option.some.injEq] at h
      subst h
      simp
  | fs, t :: rest, fs', h => by
      cases hs : step fs t with
      | none => simp [stackAfter, hs] at h
      | some r =>
          cases r with
          | inl n => simp [stackAfter, hs] at h
          | inr fs₁ =>
              simp only [stackAfter, hs] at h
              have h1 := stackAfter_length fs₁ rest fs' h
              have h2 := adr0068_i9_step_pushes_at_most_one fs fs₁ t hs
              simp only [List.length_cons]
              omega

/-- ADR 0068 I9 (stack length): the stack never holds more frames than tokens read. -/
theorem adr0068_i9_stack_le_consumed (pre : List CborToken) (fs : List Frame)
    (h : stackAfter [] pre = some fs) :
    fs.length ≤ pre.length := by
  have := stackAfter_length [] pre fs h
  simpa using this

/-- Fuel-bounded decoding that succeeds is reproduced by the unbounded decoder,
for any fuel. -/
theorem adr0068_i9_fuel_success_implies_unbounded (fuel : Nat) (tokens : List CborToken)
    (node : CborNode) (rem : List CborToken)
    (h : decodeCborFuel fuel tokens = some (node, rem)) :
    decodeUnbounded tokens = some (node, rem) := by
  unfold decodeUnbounded
  rw [fuel_item_runFrames fuel tokens node rem h [] trivial]
  simp [deliver, resume]

/-- Unbounded decoding of a tree whose depth is at most `fuel` is reproduced by the
fuel-bounded decoder. -/
theorem adr0068_i9_unbounded_within_depth_implies_fuel (fuel : Nat) (tokens : List CborToken)
    (node : CborNode) (rem : List CborToken)
    (h : decodeUnbounded tokens = some (node, rem)) (hd : node.depth ≤ fuel) :
    decodeCborFuel fuel tokens = some (node, rem) := by
  unfold decodeUnbounded at h
  obtain ⟨node', rem', _, hdec, he⟩ :=
    (runs_bounded tokens.length tokens (Nat.le_refl _)).1 [] (node, rem) trivial h
  rw [h] at he
  simp only [deliver, resume, Option.some.injEq, Prod.mk.injEq] at he
  rcases he with ⟨rfl, rfl⟩
  exact hdec fuel hd

/-- ADR 0068 I9 (agreement): within depth 256 the two decoders return the same result. -/
theorem adr0068_i9_agrees_with_fuel_within_256 (tokens : List CborToken) (node : CborNode)
    (rem : List CborToken) (hd : node.depth ≤ maxCborDepth) :
    decodeCborFuel maxCborDepth tokens = some (node, rem) ↔
      decodeUnbounded tokens = some (node, rem) :=
  ⟨adr0068_i9_fuel_success_implies_unbounded maxCborDepth tokens node rem,
   fun h => adr0068_i9_unbounded_within_depth_implies_fuel maxCborDepth tokens node rem h hd⟩

/-- `decodeUnbounded` accepts 257 nested singleton arrays, which `decodeCborFuel 256` rejects. -/
theorem adr0068_i9_unbounded_accepts_257 :
    (decodeUnbounded (nestArr 257)).isSome = true := by
  have h := nestArr_accepts 257
  cases hd : decodeCborFuel 257 (nestArr 257) with
  | none => simp [hd] at h
  | some res =>
      rcases res with ⟨node, rem⟩
      simp [adr0068_i9_fuel_success_implies_unbounded 257 _ node rem hd]

end Emet.Cbor
