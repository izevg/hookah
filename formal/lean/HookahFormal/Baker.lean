import Std

namespace HookahFormal.Baker

inductive Token where
  | fixed (sym : Nat)
  | ident (id : Nat)
  deriving DecidableEq, Repr

inductive PrevTag where
  | fixed (sym : Nat)
  | dist (d : Nat)
  deriving DecidableEq, Repr

/-- Zero-based first occurrence of a tagged token. -/
def firstIndex (p : Token) (xs : List Token) : Option Nat :=
  xs.findIdx? fun t => decide (t = p)

private theorem firstIndex_cons (p t : Token) (xs : List Token) :
    firstIndex p (t :: xs) = if t = p then some 0 else (firstIndex p xs).map Nat.succ := by
  simp [firstIndex, List.findIdx?_cons]

private theorem firstIndex_none {p : Token} {xs : List Token} :
    firstIndex p xs = none ↔ p ∉ xs := by
  simp [firstIndex]
  constructor
  · intro h hm
    exact h p hm rfl
  · intro h t ht he
    exact h (he ▸ ht)

private theorem firstIndex_some {p : Token} {xs : List Token} {j : Nat}
    (h : firstIndex p xs = some j) : xs[j]? = some p := by
  obtain ⟨hj, hit, _⟩ := List.findIdx?_eq_some_iff_getElem.mp h
  exact (List.getElem?_eq_getElem hj).trans (congrArg some (of_decide_eq_true hit))

private theorem firstIndex_lt {p : Token} {xs : List Token} {j : Nat}
    (h : firstIndex p xs = some j) : j < xs.length :=
  (List.findIdx?_eq_some_iff_findIdx_eq.mp h).1

/-- History is stored most recent token first. -/
def tag (history : List Token) : Token → PrevTag
  | .fixed sym => .fixed sym
  | .ident id => .dist (((firstIndex (.ident id) history).map Nat.succ).getD 0)

private def encodeFrom (history : List Token) : List Token → List PrevTag
  | [] => []
  | t :: ts => tag history t :: encodeFrom (t :: history) ts

def prev (xs : List Token) : List PrevTag := encodeFrom [] xs

@[simp] private theorem length_encodeFrom (history xs) :
    (encodeFrom history xs).length = xs.length := by
  induction xs generalizing history <;> simp_all [encodeFrom]

@[simp] theorem length_prev (xs) : (prev xs).length = xs.length := length_encodeFrom [] xs

private theorem encodeFrom_append (history a b : List Token) :
    encodeFrom history (a ++ b) = encodeFrom history a ++ encodeFrom (a.reverse ++ history) b := by
  induction a generalizing history with
  | nil => rfl
  | cons t ts ih => simp [encodeFrom, ih, List.reverse_cons, List.append_assoc]

private theorem encodeFrom_take (history xs : List Token) (n : Nat) :
    encodeFrom history (xs.take n) = (encodeFrom history xs).take n := by
  induction xs generalizing history n with
  | nil => simp [encodeFrom]
  | cons t ts ih => cases n <;> simp [encodeFrom, ih]

def window (xs : List Token) (i width : Nat) : List Token := (xs.drop i).take width

def clamp (offset : Nat) : PrevTag → PrevTag
  | .fixed sym => .fixed sym
  | .dist d => .dist (if offset < d then 0 else d)

private theorem clamp_tag (recent past : List Token) (t : Token) :
    clamp recent.length (tag (recent ++ past) t) = tag recent t := by
  cases t with
  | fixed => rfl
  | ident id =>
    let p := Token.ident id
    have append : firstIndex p (recent ++ past) =
        (firstIndex p recent).or ((firstIndex p past).map (· + recent.length)) :=
      List.findIdx?_append
    change clamp recent.length (.dist (((firstIndex p (recent ++ past)).map Nat.succ).getD 0)) =
      .dist (((firstIndex p recent).map Nat.succ).getD 0)
    rw [append]
    cases hr : firstIndex p recent with
    | none =>
      cases firstIndex p past with
      | none => simp [clamp]
      | some j => simp [clamp, show recent.length < (j + recent.length).succ by omega]
    | some j =>
      have hl := firstIndex_lt hr
      simp [clamp, show ¬recent.length < j.succ by omega]

private theorem encodeFrom_clamp (recent past xs : List Token) (h : Nat) :
    (encodeFrom recent xs)[h]? =
      (encodeFrom (recent ++ past) xs)[h]?.map (clamp (recent.length + h)) := by
  induction xs generalizing recent h with
  | nil => simp [encodeFrom]
  | cons t ts ih =>
    cases h with
    | zero => simp [encodeFrom, clamp_tag]
    | succ h =>
      simpa only [encodeFrom, List.getElem?_cons_succ, List.length_cons,
        Nat.succ_add, Nat.add_succ, List.cons_append] using ih (t :: recent) h

theorem clamped_substring_lemma (s : List Token) (i width h : Nat) (hw : h < width) :
    (prev (window s i width))[h]? = (prev s)[i + h]?.map (clamp h) := by
  by_cases hi : i ≤ s.length
  · have hl : (s.take i).length = i := by simp [hi]
    have split : prev s = prev (s.take i) ++ encodeFrom (s.take i).reverse (s.drop i) := by
      conv => lhs; unfold prev; rw [← List.take_append_drop i s, encodeFrom_append]
      simp [prev]
    rw [split, List.getElem?_append_right (by simp [hl])]
    rw [length_prev, hl, show i + h - i = h by omega]
    unfold prev window
    rw [encodeFrom_take, List.getElem?_take_of_lt hw]
    simpa using encodeFrom_clamp [] (s.take i).reverse (s.drop i) h
  · have hd : s.drop i = [] := List.drop_eq_nil_of_le (by omega)
    have hs : (prev s)[i + h]? = none := List.getElem?_eq_none (by simp; omega)
    rw [hs]
    simp [window, hd, prev, encodeFrom]

private theorem prev_take (xs : List Token) (n : Nat) :
    prev (xs.take n) = (prev xs).take n := encodeFrom_take [] xs n

private theorem prev_drop_eq (a b : List Token) (i : Nat) (h : prev a = prev b) :
    prev (a.drop i) = prev (b.drop i) := by
  apply List.ext_getElem?
  intro j
  let width := j + 1
  have atOffset (xs : List Token) :
      (prev (xs.drop i))[j]? = (prev xs)[i + j]?.map (clamp j) := by
    have proof := clamped_substring_lemma xs i width j (by omega)
    rwa [window, prev_take, List.getElem?_take_of_lt (by omega : j < width)] at proof
  rw [atOffset, atOffset, h]

inductive LeftSig where
  | fixed (sym : Nat)
  | idOffset (first : Nat)
  deriving DecidableEq, Repr

def leftSig (p : Token) (xs : List Token) : LeftSig :=
  match p with
  | .fixed s => .fixed s
  | .ident x => .idOffset (((firstIndex (.ident x) xs).map Nat.succ).getD 0)

private theorem tag_fixed_snoc (history : List Token) (s : Nat) (t : Token) :
    tag (history ++ [.fixed s]) t = tag history t := by
  cases t with
  | fixed => rfl
  | ident id =>
    simp [tag, firstIndex, List.findIdx?_cons]

private theorem tag_ident_snoc_ne (history : List Token) (x : Nat) (t : Token)
    (hne : t ≠ .ident x) : tag (history ++ [.ident x]) t = tag history t := by
  cases t with
  | fixed => rfl
  | ident id =>
    have hxi : x ≠ id := fun h => hne (by rw [h])
    simp [tag, firstIndex, List.findIdx?_cons, hxi]

private theorem tag_ident_snoc_of_mem (history : List Token) (x : Nat) (t : Token)
    (hm : Token.ident x ∈ history) : tag (history ++ [.ident x]) t = tag history t := by
  by_cases he : t = .ident x
  · subst t
    cases hf : firstIndex (.ident x) history with
    | none => exact False.elim (firstIndex_none.mp hf hm)
    | some j =>
      simp only [firstIndex] at hf
      simp [tag, firstIndex, hf]
  · exact tag_ident_snoc_ne history x t he

private theorem encodeFrom_fixed_snoc (history xs : List Token) (s : Nat) :
    encodeFrom (history ++ [.fixed s]) xs = encodeFrom history xs := by
  induction xs generalizing history with
  | nil => rfl
  | cons t ts ih => rw [encodeFrom, encodeFrom, tag_fixed_snoc, ← List.cons_append, ih]

private theorem encodeFrom_ident_snoc_of_mem (history xs : List Token) (x : Nat)
    (hm : Token.ident x ∈ history) :
    encodeFrom (history ++ [.ident x]) xs = encodeFrom history xs := by
  induction xs generalizing history with
  | nil => rfl
  | cons t ts ih =>
    rw [encodeFrom, encodeFrom, tag_ident_snoc_of_mem _ _ _ hm, ← List.cons_append,
      ih _ (List.mem_cons_of_mem _ hm)]

/-- With a fresh predecessor, only the first matching position can change. -/
private theorem encodeFrom_ident_snoc_fresh (history xs : List Token) (x : Nat)
    (hm : Token.ident x ∉ history) :
    encodeFrom (history ++ [.ident x]) xs =
      match firstIndex (.ident x) xs with
      | none => encodeFrom history xs
      | some j => (encodeFrom history xs).set j (.dist (history.length + j + 1)) := by
  induction xs generalizing history with
  | nil => rfl
  | cons t ts ih =>
    rw [firstIndex_cons]
    by_cases he : t = .ident x
    · subst t
      have hf := firstIndex_none.mpr hm
      simp only [firstIndex] at hf
      rw [encodeFrom, ← List.cons_append, encodeFrom_ident_snoc_of_mem _ _ _ (by simp)]
      simp [encodeFrom, tag, firstIndex, hf, List.findIdx?_cons]
    · have hn : Token.ident x ∉ t :: history := by simp [Ne.symm he, hm]
      rw [ite_eq_right he, encodeFrom, tag_ident_snoc_ne _ _ _ he, ← List.cons_append, ih _ hn]
      cases hi : firstIndex (.ident x) ts <;>
        simp [encodeFrom, Nat.succ_eq_add_one, Nat.add_assoc, Nat.add_left_comm]

private theorem encodeFrom_first_ident_zero (history xs : List Token) (x j : Nat)
    (hm : Token.ident x ∉ history) (hf : firstIndex (.ident x) xs = some j) :
    (encodeFrom history xs)[j]? = some (.dist 0) := by
  induction xs generalizing history j with
  | nil => simp [firstIndex] at hf
  | cons t ts ih =>
    rw [firstIndex_cons] at hf
    by_cases he : t = .ident x
    · subst t
      simp only [ite_true, Option.some.injEq] at hf
      subst j
      simp [encodeFrom, tag, firstIndex_none.mpr hm]
    · have hn : Token.ident x ∉ t :: history := by simp [Ne.symm he, hm]
      rw [ite_eq_right he] at hf
      cases hi : firstIndex (.ident x) ts with
      | none => simp [hi] at hf
      | some k =>
        simp only [hi, Option.map_some, Option.some.injEq] at hf
        subst j
        exact ih (t :: history) k hn hi

private theorem prev_cons_fixed (s : Nat) (xs : List Token) :
    prev (.fixed s :: xs) = .fixed s :: prev xs := by
  exact congrArg (List.cons (.fixed s)) (encodeFrom_fixed_snoc [] xs s)

private theorem prev_cons_ident (x : Nat) (xs : List Token) :
    prev (.ident x :: xs) = .dist 0 ::
      match firstIndex (.ident x) xs with
      | none => prev xs
      | some j => (prev xs).set j (.dist (j + 1)) := by
  exact congrArg (List.cons (PrevTag.dist 0))
    (by simpa [prev] using encodeFrom_ident_snoc_fresh [] xs x (by simp))

private theorem first_dist_zero (x : Nat) (xs : List Token) (j : Nat)
    (h : firstIndex (.ident x) xs = some j) : (prev xs)[j]? = some (.dist 0) :=
  encodeFrom_first_ident_zero [] xs x j (by simp) h

theorem left_signature_equiv (p q : Token) (a b : List Token) (h : prev a = prev b) :
    prev (p :: a) = prev (q :: b) ↔ leftSig p a = leftSig q b := by
  cases p <;> cases q
  · simp [prev_cons_fixed, h, leftSig]
  · rename_i _ y
    cases firstIndex (.ident y) b <;> simp [prev_cons_fixed, prev_cons_ident, leftSig]
  · rename_i x _
    cases firstIndex (.ident x) a <;> simp [prev_cons_fixed, prev_cons_ident, leftSig]
  · rename_i x y
    rw [prev_cons_ident, prev_cons_ident]
    cases ha : firstIndex (.ident x) a with
    | none =>
      cases hb : firstIndex (.ident y) b with
      | none => simp [h, leftSig, ha, hb]
      | some j =>
        simp only [List.cons.injEq, true_and, leftSig, ha, hb, Option.map_none, Option.getD_none,
          Option.map_some, Option.getD_some, LeftSig.idOffset.injEq,
          show 0 ≠ j.succ by omega, iff_false]
        intro he
        have ht := first_dist_zero y b j hb
        have hs := congrArg (fun ts : List PrevTag => ts[j]?) he
        rw [h, ht, List.getElem?_set_self (by simpa using firstIndex_lt hb)] at hs
        simp at hs
    | some i =>
      have hi := first_dist_zero x a i ha
      have il : i < (prev a).length := by simpa using firstIndex_lt ha
      cases hb : firstIndex (.ident y) b with
      | none =>
        simp only [List.cons.injEq, true_and, leftSig, ha, hb, Option.map_some, Option.getD_some,
          Option.map_none, Option.getD_none, LeftSig.idOffset.injEq, Nat.succ_ne_zero, iff_false]
        intro he
        have hs := congrArg (fun ts : List PrevTag => ts[i]?) he
        rw [List.getElem?_set_self il, ← h, hi] at hs
        simp at hs
      | some j =>
        simp only [List.cons.injEq, true_and, leftSig, ha, hb, Option.map_some, Option.getD_some,
          LeftSig.idOffset.injEq, Nat.succ.injEq]
        constructor
        · intro he
          by_cases hn : i = j
          · exact hn
          · have hs := congrArg (fun ts : List PrevTag => ts[i]?) he
            rw [List.getElem?_set_self il, List.getElem?_set_ne (Ne.symm hn), ← h, hi] at hs
            simp at hs
        · rintro rfl
          rw [h]

def rename (f : Nat → Nat) : Token → Token
  | .fixed s => .fixed s
  | .ident x => .ident (f x)

/-- The two list maps make the functions inverse on the identifiers that occur. -/
def RenamingPair (a b : List Token) : Prop :=
  ∃ f g : Nat → Nat, a.map (rename f) = b ∧ b.map (rename g) = a

private theorem inverse_of_maps {a b : List Token} {f g : Nat → Nat}
    (hf : a.map (rename f) = b) (hg : b.map (rename g) = a) (x : Nat)
    (hm : Token.ident x ∈ a) : g (f x) = x := by
  obtain ⟨i, hi, he⟩ := List.mem_iff_getElem.mp hm
  have ha : a[i]? = some (.ident x) := (List.getElem?_eq_getElem hi).trans (congrArg some he)
  have hmap := congrArg (fun ts : List Token => ts[i]?) hf
  have hback := congrArg (fun ts : List Token => ts[i]?) hg
  simp only [List.getElem?_map, ha, Option.map_some, rename] at hmap
  simpa [← hmap, ha, rename] using hback

theorem renaming_inverse_on_support {a b : List Token} {f g : Nat → Nat}
    (hf : a.map (rename f) = b) (hg : b.map (rename g) = a) :
    (∀ x, Token.ident x ∈ a → g (f x) = x) ∧
    (∀ y, Token.ident y ∈ b → f (g y) = y) :=
  ⟨inverse_of_maps hf hg, inverse_of_maps hg hf⟩

private theorem firstIndex_of_maps {a b : List Token} {f g : Nat → Nat} {x y : Nat}
    (hf : a.map (rename f) = b) (hg : b.map (rename g) = a) (fx : f x = y)
    (gy : g y = x) : firstIndex (.ident x) a = firstIndex (.ident y) b := by
  induction a generalizing b with
  | nil => subst b; rfl
  | cons t ts ih =>
    cases b with
    | nil => simp at hf
    | cons u us =>
      simp only [List.map_cons, List.cons.injEq] at hf hg
      rw [firstIndex_cons, firstIndex_cons, ih hf.2 hg.2]
      have he : t = .ident x ↔ u = .ident y := by
        constructor
        · rintro rfl
          exact hf.1.symm.trans (congrArg Token.ident fx)
        · rintro rfl
          exact hg.1.symm.trans (congrArg Token.ident gy)
      simp only [he]

private theorem prev_of_maps {a b : List Token} {f g : Nat → Nat}
    (hf : a.map (rename f) = b) (hg : b.map (rename g) = a) : prev a = prev b := by
  induction a generalizing b with
  | nil => subst b; rfl
  | cons t ts ih =>
    cases b with
    | nil => simp at hf
    | cons u us =>
      simp only [List.map_cons, List.cons.injEq] at hf hg
      apply (left_signature_equiv t u ts us (ih hf.2 hg.2)).mpr
      cases t with
      | fixed s =>
        have he : u = .fixed s := hf.1.symm
        subst u
        rfl
      | ident x =>
        have he : u = .ident (f x) := hf.1.symm
        subst u
        have gi : g (f x) = x := Token.ident.inj hg.1
        simp only [leftSig, firstIndex_of_maps hf.2 hg.2 rfl gi]

private def extendRenaming (f : Nat → Nat) (x y : Nat) (z : Nat) : Nat :=
  if z = x then y else f z

private theorem rename_fresh {a : List Token} {f : Nat → Nat} {x y : Nat}
    (h : Token.ident x ∉ a) : a.map (rename (extendRenaming f x y)) = a.map (rename f) := by
  apply List.map_congr_left
  intro t ht
  cases t with
  | fixed => rfl
  | ident z =>
    have hn : z ≠ x := fun he => h (he ▸ ht)
    simp [rename, extendRenaming, hn]

private theorem maps_of_prev {a b : List Token} (h : prev a = prev b) : RenamingPair a b := by
  induction a generalizing b with
  | nil =>
    have hl := congrArg List.length h
    simp only [length_prev] at hl
    have hb : b = [] := List.eq_nil_of_length_eq_zero hl.symm
    subst b
    exact ⟨id, id, rfl, rfl⟩
  | cons t ts ih =>
    cases b with
    | nil =>
      have hl := congrArg List.length h
      simp at hl
    | cons u us =>
      have htail : prev ts = prev us := prev_drop_eq _ _ 1 h
      obtain ⟨f, g, hf, hg⟩ := ih htail
      have hs := (left_signature_equiv t u ts us htail).mp h
      cases t <;> cases u
      · rename_i s r
        have he : s = r := LeftSig.fixed.inj hs
        subst r
        exact ⟨f, g, by simp [rename, hf], by simp [rename, hg]⟩
      · contradiction
      · contradiction
      · rename_i x y
        have he : firstIndex (.ident x) ts = firstIndex (.ident y) us := by
          cases ha : firstIndex (.ident x) ts <;> cases hb : firstIndex (.ident y) us <;>
            simp_all [leftSig]
        cases ha : firstIndex (.ident x) ts with
        | none =>
          have hb : firstIndex (.ident y) us = none := he.symm.trans ha
          refine ⟨extendRenaming f x y, extendRenaming g y x, ?_, ?_⟩
          · simp [rename, extendRenaming, rename_fresh (firstIndex_none.mp ha), hf]
          · simp [rename, extendRenaming, rename_fresh (firstIndex_none.mp hb), hg]
        | some j =>
          have hx := firstIndex_some ha
          have hy := firstIndex_some (he.symm.trans ha)
          have hForward := congrArg (fun xs : List Token => xs[j]?) hf
          have hBackward := congrArg (fun xs : List Token => xs[j]?) hg
          simp only [List.getElem?_map, hx, hy, Option.map_some, rename, Option.some.injEq,
            Token.ident.injEq] at hForward hBackward
          exact ⟨f, g, by simp [rename, hForward, hf], by simp [rename, hBackward, hg]⟩

theorem prev_eq_iff_bijection (a b : List Token) : prev a = prev b ↔ RenamingPair a b :=
  ⟨maps_of_prev, fun ⟨_, _, hf, hg⟩ => prev_of_maps hf hg⟩

/-- Shared fixed-symbol tag offset (`2^32`), matching `FIXED_TAG` in `baker_oracle.py`. -/
def fixedTagOffset : Int := 2 ^ 32

/-- Distance codes are their distances. Fixed symbols use `2^32 + sym`,
    matching the Z5 oracle's `FIXED_TAG + sym` convention. -/
def code : PrevTag → Int
  | .fixed s => fixedTagOffset + Int.ofNat s
  | .dist d => Int.ofNat d

/-- The first coefficient has the highest power of the base. -/
def polynomialHash (base : Int) : List PrevTag → Int
  | [] => 0
  | z :: zs => code z * base ^ zs.length + polynomialHash base zs

def hash64 (base : Int) (zs : List PrevTag) : Int :=
  polynomialHash base zs % (2 ^ 64)

private theorem poly_snoc (base : Int) (zs : List PrevTag) (z : PrevTag) :
    polynomialHash base (zs ++ [z]) = polynomialHash base zs * base + code z := by
  induction zs with
  | nil => simp [polynomialHash]
  | cons head tail ih =>
    simp only [List.cons_append, polynomialHash, List.length_append, List.length_singleton,
      ih, Int.pow_succ, Int.add_mul, Int.mul_assoc, Int.add_assoc]

private theorem poly_set (base : Int) (zs : List PrevTag) (j : Nat) (old new : PrevTag)
    (h : zs[j]? = some old) :
    polynomialHash base (zs.set j new) =
      polynomialHash base zs + (code new - code old) * base ^ (zs.length - 1 - j) := by
  induction zs generalizing j with
  | nil => simp at h
  | cons head tail ih =>
    cases j with
    | zero =>
      have he : head = old := Option.some.inj h
      subst head
      simp only [List.set_cons_zero, polynomialHash, List.length_cons, Nat.add_sub_cancel,
        Nat.sub_zero, Int.sub_mul]
      omega
    | succ j =>
      simp only [List.getElem?_cons_succ] at h
      simp only [List.set_cons_succ, polynomialHash, List.length_set, List.length_cons,
        ih j h, Nat.add_sub_cancel, ← Int.add_assoc]
      rw [show tail.length - 1 - j = tail.length - (j + 1) by omega]

/-- The outgoing identifier contributes a correction only if its successor survives. -/
def slideCorrection (base : Int) (outgoing : Token) (survivors : List Token) : Int :=
  match outgoing with
  | .fixed _ => 0
  | .ident x => match firstIndex (.ident x) survivors with
    | none => 0
    | some j => Int.ofNat (j + 1) * base ^ (survivors.length - j)

private theorem poly_remove_outgoing (base : Int) (outgoing : Token) (survivors : List Token) :
    (polynomialHash base (prev (outgoing :: survivors)) -
        code (tag [] outgoing) * base ^ survivors.length) * base =
      polynomialHash base (prev survivors) * base + slideCorrection base outgoing survivors := by
  cases outgoing with
  | fixed s =>
    simp [prev_cons_fixed, polynomialHash, tag, slideCorrection, Int.add_comm]
  | ident x =>
    rw [prev_cons_ident]
    cases h : firstIndex (.ident x) survivors with
    | none =>
      rw [slideCorrection, h]
      simp [polynomialHash, tag, firstIndex, code]
    | some j =>
      have hn := firstIndex_lt h
      rw [polynomialHash, poly_set base _ j _ _ (first_dist_zero x survivors j h),
        slideCorrection, h]
      simp [tag, firstIndex, code, Int.add_mul, Int.mul_assoc, ← Int.pow_succ,
        show survivors.length - 1 - j + 1 = survivors.length - j by omega]

private theorem rolling_hash_block (base : Int) (outgoing : Token) (survivors : List Token)
    (incoming : Token) :
    hash64 base (prev (survivors ++ [incoming])) =
      ((hash64 base (prev (outgoing :: survivors)) -
          code (tag [] outgoing) * base ^ survivors.length) * base +
        code (tag survivors.reverse incoming) - slideCorrection base outgoing survivors) %
        (2 ^ 64) := by
  have he := poly_remove_outgoing base outgoing survivors
  have step : prev (survivors ++ [incoming]) = prev survivors ++ [tag survivors.reverse incoming] := by
    simp [prev, encodeFrom_append, encodeFrom]
  rw [step]
  unfold hash64
  rw [poly_snoc]
  let m : Int := 2 ^ 64
  let old := polynomialHash base (prev (outgoing :: survivors))
  let head := code (tag [] outgoing) * base ^ survivors.length
  let next := code (tag survivors.reverse incoming)
  let corr := slideCorrection base outgoing survivors
  have hmul : ((old % m - head) * base) % m = ((old - head) * base) % m := by
    rw [Int.mul_emod (old % m - head), Int.mul_emod (old - head), Int.emod_sub_emod]
  change (polynomialHash base (prev survivors) * base + next) % m =
    ((old % m - head) * base + next - corr) % m
  calc
    _ = ((polynomialHash base (prev survivors) * base + corr) + next - corr) % m := by
      congr 1
      omega
    _ = ((old - head) * base + next - corr) % m := by rw [he]
    _ = (((((old - head) * base) % m) + next) % m - corr) % m := by
      simp only [Int.emod_sub_emod, Int.emod_add_emod]
    _ = _ := by rw [← hmul, Int.emod_sub_emod, Int.add_sub_assoc, Int.emod_add_emod, ← Int.add_sub_assoc]

theorem rolling_hash_slide_correction (base : Int) (s : List Token) (i width : Nat)
    (hw : 1 ≤ width) (hs : i + width < s.length) :
    hash64 base (prev (window s (i + 1) width)) =
      ((hash64 base (prev (window s i width)) -
          code (tag [] s[i]) * base ^ (width - 1)) * base +
        code (((prev s)[i + width]?.map (clamp (width - 1))).getD (.dist 0)) -
        slideCorrection base s[i] (window s (i + 1) (width - 1))) % (2 ^ 64) := by
  have hi : i < s.length := by omega
  have hd : s.drop i = s[i] :: s.drop (i + 1) := List.drop_eq_getElem_cons hi
  let survivors := window s (i + 1) (width - 1)
  have len : survivors.length = width - 1 := by
    dsimp [survivors, window]
    simp only [List.length_take, List.length_drop]
    omega
  have oldWindow : window s i width = s[i] :: survivors := by
    have widthEq : width = (width - 1) + 1 := by omega
    conv => lhs; unfold window; rw [hd, widthEq]
    rfl
  have newWindow : window s (i + 1) width = survivors ++ [s[i + width]] := by
    have hl : width - 1 < (s.drop (i + 1)).length := by simp; omega
    have he := List.take_succ_eq_append_getElem hl
    have ht : (s.drop (i + 1))[width - 1] = s[i + width] := by
      rw [List.getElem_drop]
      congr 1
      omega
    rw [ht] at he
    simpa only [window, survivors, show width - 1 + 1 = width by omega] using he
  have htag := clamped_substring_lemma s (i + 1) width (width - 1) (by omega)
  have hidx : i + 1 + (width - 1) = i + width := by omega
  rw [hidx, newWindow] at htag
  have atIncoming :
      (prev (survivors ++ [s[i + width]]))[width - 1]? =
        some (tag survivors.reverse s[i + width]) := by
    rw [show prev (survivors ++ [s[i + width]]) =
      prev survivors ++ [tag survivors.reverse s[i + width]] by
        simp [prev, encodeFrom_append, encodeFrom]]
    rw [List.getElem?_append_right (by simp [len]), length_prev, len, Nat.sub_self]
    rfl
  rw [atIncoming] at htag
  rw [newWindow, oldWindow, ← htag]
  simpa only [Option.getD_some, len] using rolling_hash_block base s[i] survivors s[i + width]

/-- Bound both aligned segments and the same-file nonoverlap cap. -/
def matchLimit (a b : List Token) (cap start : Nat) : Nat :=
  min cap (min a.length b.length - start)

abbrev Matches (a b : List Token) (start len : Nat) : Prop :=
  prev (window a start len) = prev (window b start len)

private theorem matches_prefix {a b : List Token} {i h k : Nat}
    (hk : k ≤ h) (hm : Matches a b i h) : Matches a b i k := by
  have eqTake (s : List Token) : prev (window s i k) =
      (prev (window s i h)).take k := by
    rw [← prev_take]
    simp [window, List.take_take, Nat.min_eq_left hk]
  show prev (window a i k) = prev (window b i k)
  rw [eqTake, eqTake, hm]

private theorem matches_suffix {a b : List Token} {i h : Nat}
    (hm : Matches a b i h) : Matches a b (i + 1) (h - 1) := by
  simpa [Matches, window, List.drop_take] using prev_drop_eq _ _ 1 hm

private def nextTag (tags : List PrevTag) (i h : Nat) : Option PrevTag :=
  tags[i + h]?.map (clamp h)

private theorem match_next {a b : List Token} {i h : Nat}
    (hm : Matches a b i h) : Matches a b i (h + 1) ↔ nextTag (prev a) i h = nextTag (prev b) i h := by
  have next (s : List Token) : (prev (window s i (h + 1)))[h]? = nextTag (prev s) i h :=
    clamped_substring_lemma s i _ h (by omega)
  have split (s : List Token) : prev (window s i (h + 1)) =
      prev (window s i h) ++ (nextTag (prev s) i h).toList := by
    rw [← next]
    simp only [window, prev_take, List.getElem?_take_of_lt (by omega : h < h + 1)]
    exact List.take_add_one
  constructor
  · intro hh
    rw [← next, ← next, hh]
  · intro he
    show prev (window a i (h + 1)) = prev (window b i (h + 1))
    rw [split, split, hm, he]

private def extendRight (a b : List PrevTag) (i h : Nat) : Nat → Nat
  | 0 => h
  | room + 1 =>
    if nextTag a i h = nextTag b i h then extendRight a b i (h + 1) room else h

private theorem extendRight_spec {a b : List Token} {i h room : Nat}
    (hm : Matches a b i h) :
    let result := extendRight (prev a) (prev b) i h room
    h ≤ result ∧ result ≤ h + room ∧ Matches a b i result ∧
      (result < h + room → ¬Matches a b i (result + 1)) := by
  induction room generalizing h with
  | zero => simpa only [extendRight, Nat.add_zero, Nat.le_refl, true_and, Nat.lt_irrefl,
      false_implies, and_true] using hm
  | succ room ih =>
    dsimp only
    rw [extendRight]
    by_cases he : nextTag (prev a) i h = nextTag (prev b) i h
    · rw [ite_eq_left he]
      obtain ⟨lo, hi, hr, blocked⟩ := ih ((match_next hm).mpr he)
      exact ⟨by omega, by omega, hr, fun hRoom => blocked (by omega)⟩
    · rw [ite_eq_right he]
      exact ⟨Nat.le_refl _, by omega, hm, fun _ => mt (match_next hm).mp he⟩

/-- The predecessor check uses the full right-maximal match and the nonoverlap cap. -/
private def canExtendLeft (a b : List Token) (cap : Nat) : Nat → Nat → Bool
  | 0, _ => false
  | i + 1, h =>
    match a[i]?, b[i]? with
    | some p, some q => decide (h < cap ∧ leftSig p (window a (i + 1) h) =
      leftSig q (window b (i + 1) h))
    | _, _ => false

def LeftExtendible (a b : List Token) (cap i h : Nat) : Prop :=
  0 < i ∧ h < cap ∧ Matches a b (i - 1) (h + 1)

private theorem canExtendLeft_iff {a b : List Token} {cap i h : Nat}
    (positive : 0 < h) (fits : h ≤ matchLimit a b cap i) (hm : Matches a b i h) :
    canExtendLeft a b cap i h = true ↔ LeftExtendible a b cap i h := by
  cases i with
  | zero => simp [canExtendLeft, LeftExtendible]
  | succ i =>
    have hf := (Nat.le_min.mp fits).2
    have hbnd := Nat.min_le_right a.length b.length
    have habnd := Nat.min_le_left a.length b.length
    have ha : i < a.length := by omega
    have hb : i < b.length := by omega
    have withHead (s : List Token) (hj : i < s.length) :
        window s i (h + 1) = s[i] :: window s (i + 1) h := by
      unfold window
      rw [List.drop_eq_getElem_cons hj]
      rfl
    simp only [canExtendLeft, List.getElem?_eq_getElem ha, List.getElem?_eq_getElem hb,
      LeftExtendible, Nat.zero_lt_succ, true_and, Nat.add_sub_cancel, decide_eq_true_eq]
    unfold Matches
    rw [withHead a ha, withHead b hb, left_signature_equiv _ _ _ _ hm]

def MaximalEligible (a b : List Token) (cap width start len : Nat) : Prop :=
  width ≤ len ∧ len ≤ matchLimit a b cap start ∧ Matches a b start len ∧
    (len < matchLimit a b cap start → ¬Matches a b start (len + 1)) ∧
    ¬LeftExtendible a b cap start len

/-- Visit each start once in order. The cached length is the verified overlap
    with the previous match. Only matching seeds enter the right extension. -/
private def scanFrom (a b : List Token) (rawA rawB : List PrevTag)
    (cap width i known : Nat) :
    Nat → List (Nat × Nat)
  | 0 => []
  | remaining + 1 =>
    let limit := matchLimit a b cap i
    if width ≤ limit ∧ Matches a b i width then
      let seed := max width known
      let len := extendRight rawA rawB i seed (limit - seed)
      let here := if canExtendLeft a b cap i len then [] else [(i, len)]
      here ++ scanFrom a b rawA rawB cap width (i + 1) (len - 1) remaining
    else scanFrom a b rawA rawB cap width (i + 1) 0 remaining

/-- A completed scan covers one aligned diagonal between segment boundaries. -/
def diagonalScan (a b : List Token) (cap width : Nat) : List (Nat × Nat) :=
  scanFrom a b (prev a) (prev b) cap width 0 0 (min a.length b.length)

private theorem limit_suffix {a b : List Token} {cap i h : Nat}
    (hh : h ≤ matchLimit a b cap i) : h - 1 ≤ matchLimit a b cap (i + 1) := by
  have hb := Nat.le_min.mp hh
  exact Nat.le_min.mpr ⟨by omega, by omega⟩

private theorem rightMaximal_unique {a b : List Token} {i limit r s : Nat}
    (rf : r ≤ limit) (rm : Matches a b i r) (rr : r < limit → ¬Matches a b i (r + 1))
    (sf : s ≤ limit) (sm : Matches a b i s) (sr : s < limit → ¬Matches a b i (s + 1)) :
    r = s := by
  rcases Nat.lt_trichotomy r s with hr | he | hs
  · exact False.elim (rr (by omega) (matches_prefix (by omega) sm))
  · exact he
  · exact False.elim (sr (by omega) (matches_prefix (by omega) rm))

private theorem scanFrom_spec {a b : List Token} {cap width i known n start len : Nat}
    (hw : 1 ≤ width) (hk : known ≤ matchLimit a b cap i)
    (hKnown : Matches a b i known) :
    (start, len) ∈ scanFrom a b (prev a) (prev b) cap width i known n ↔
      i ≤ start ∧ start < i + n ∧ MaximalEligible a b cap width start len := by
  induction n generalizing i known with
  | zero =>
    simp only [scanFrom, List.not_mem_nil, Nat.add_zero, false_iff]
    omega
  | succ n ih =>
    let limit := matchLimit a b cap i
    by_cases hs : width ≤ limit ∧ Matches a b i width
    · let seed := max width known
      let result := extendRight (prev a) (prev b) i seed (limit - seed)
      have seedFit : seed ≤ limit := Nat.max_le.mpr ⟨hs.1, hk⟩
      have seedMatches : Matches a b i seed := by
        dsimp [seed]
        rcases Nat.le_total width known with h | h
        · rw [Nat.max_eq_right h]
          exact hKnown
        · rw [Nat.max_eq_left h]
          exact hs.2
      obtain ⟨lo, hi, hm, right⟩ := extendRight_spec (room := limit - seed) seedMatches
      have hWidth : width ≤ result := Nat.le_trans (Nat.le_max_left ..) lo
      have hFit : result ≤ limit := by omega
      have hRight : result < limit → ¬Matches a b i (result + 1) :=
        fun hr => right (by omega)
      have left := canExtendLeft_iff (by omega : 0 < result) hFit hm
      have tail := ih (i := i + 1) (known := result - 1) (limit_suffix hFit) (matches_suffix hm)
      rw [scanFrom, ite_eq_left hs]
      change (start, len) ∈ (if canExtendLeft a b cap i result then [] else [(i, result)]) ++
        scanFrom a b (prev a) (prev b) cap width (i + 1) (result - 1) n ↔ _
      rw [List.mem_append, tail]
      constructor
      · rintro (here | later)
        · have notLeft : ¬LeftExtendible a b cap i result := by
            intro hl
            simp [left.mpr hl] at here
          have hPair : (start, len) = (i, result) := by
            simpa [show canExtendLeft a b cap i result ≠ true from mt left.mp notLeft] using here
          cases Prod.mk.inj hPair with
          | intro hStart hLen =>
            subst start len
            exact ⟨by omega, by omega, hWidth, hFit, hm, hRight, notLeft⟩
        · exact ⟨by omega, by omega, later.2.2⟩
      · rintro ⟨hStart, hEnd, hMax⟩
        by_cases he : start = i
        · subst start
          obtain ⟨_, fits, matchLen, rightLen, notLeft⟩ := hMax
          have heq := rightMaximal_unique hFit hm hRight fits matchLen rightLen
          subst len
          exact Or.inl (by simp [show canExtendLeft a b cap i result ≠ true from mt left.mp notLeft])
        · exact Or.inr ⟨by omega, by omega, hMax⟩
    · rw [scanFrom, ite_eq_right hs, ih (Nat.zero_le _) (by rfl)]
      constructor
      · rintro ⟨hStart, hEnd, hMax⟩
        exact ⟨by omega, by omega, hMax⟩
      · rintro ⟨hStart, hEnd, hMax⟩
        have hn : start ≠ i := by
          rintro rfl
          exact hs ⟨Nat.le_trans hMax.1 hMax.2.1, matches_prefix hMax.1 hMax.2.2.1⟩
        exact ⟨by omega, by omega, hMax⟩

/-- Soundness and completeness for every finite aligned diagonal. -/
theorem maximal_diagonal_completeness (a b : List Token) (cap width i h : Nat)
    (hw : 1 ≤ width) :
    (i, h) ∈ diagonalScan a b cap width ↔ MaximalEligible a b cap width i h := by
  rw [diagonalScan, scanFrom_spec hw (Nat.zero_le _) (by rfl)]
  constructor
  · exact fun hp => hp.2.2
  · intro hm
    have hf := (Nat.le_min.mp hm.2.1).2
    have hn := hm.1
    exact ⟨Nat.zero_le _, by omega, hm⟩

end HookahFormal.Baker
