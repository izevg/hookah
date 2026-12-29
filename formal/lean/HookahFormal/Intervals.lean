import Std

namespace HookahFormal.Intervals

structure Interval where
  lo : Nat
  hi : Nat
  valid : lo ≤ hi

def inInterval (x : Nat) (iv : Interval) : Prop := iv.lo ≤ x ∧ x < iv.hi

def inUnion (x : Nat) (ivs : List Interval) : Prop :=
  ∃ iv ∈ ivs, inInterval x iv

private theorem inUnion_cons {x iv ivs} :
    inUnion x (iv :: ivs) ↔ inInterval x iv ∨ inUnion x ivs := by
  simp only [inUnion, List.mem_cons]
  constructor
  · rintro ⟨u, rfl | hm, hx⟩
    · exact Or.inl hx
    · exact Or.inr ⟨u, hm, hx⟩
  · rintro (hx | ⟨u, hu, hx⟩)
    · exact ⟨iv, Or.inl rfl, hx⟩
    · exact ⟨u, Or.inr hu, hx⟩

private def join (a b : Interval) : Interval :=
  ⟨a.lo, max a.hi b.hi, Nat.le_trans a.valid (Nat.le_max_left ..)⟩

private theorem inInterval_join {x : Nat} {a b : Interval}
    (hlo : a.lo ≤ b.lo) (htouch : b.lo ≤ a.hi) :
    inInterval x (join a b) ↔ inInterval x a ∨ inInterval x b := by
  simp only [inInterval, join]
  rw [Nat.max_def]
  split <;> omega

/-- Sweep sorted nonempty intervals, coalescing overlap and adjacency. -/
def mergeSorted (current : Interval) : List Interval → List Interval
  | [] => [current]
  | next :: rest =>
    if next.lo ≤ current.hi then mergeSorted (join current next) rest
    else current :: mergeSorted next rest

private def nonempty (ivs : List Interval) : List Interval :=
  ivs.filter fun iv => decide (iv.lo < iv.hi)

private def sortedInput (ivs : List Interval) : List Interval :=
  (nonempty ivs).mergeSort fun a b => decide (a.lo ≤ b.lo)

def mergeIntervals (ivs : List Interval) : List Interval :=
  match sortedInput ivs with
  | [] => []
  | first :: rest => mergeSorted first rest

private theorem mergeSorted_union {x : Nat} {current : Interval} {rest : List Interval}
    (h : (current :: rest).Pairwise fun a b => a.lo ≤ b.lo) :
    inUnion x (mergeSorted current rest) ↔ inUnion x (current :: rest) := by
  induction rest generalizing current with
  | nil => rfl
  | cons next rest ih =>
    obtain ⟨lower, sorted⟩ := List.pairwise_cons.mp h
    have hLo := lower next (by simp)
    by_cases hTouch : next.lo ≤ current.hi
    · have joined : (join current next :: rest).Pairwise (fun a b => a.lo ≤ b.lo) :=
        List.pairwise_cons.mpr ⟨fun iv hm => lower iv (List.mem_cons_of_mem _ hm),
          (List.pairwise_cons.mp sorted).2⟩
      rw [mergeSorted, ite_eq_left hTouch, ih joined]
      simp only [inUnion_cons, inInterval_join hLo hTouch, or_assoc]
    · rw [mergeSorted, ite_eq_right hTouch, inUnion_cons, ih sorted, ← inUnion_cons]

private theorem sortedInput_sorted (ivs : List Interval) :
    (sortedInput ivs).Pairwise fun a b => a.lo ≤ b.lo := by
  unfold sortedInput
  apply List.Pairwise.imp (R := fun a b : Interval => decide (a.lo ≤ b.lo) = true)
  · intro a b h
    exact of_decide_eq_true h
  apply List.pairwise_mergeSort
  · intro a b c
    simp only [decide_eq_true_eq]
    exact Nat.le_trans
  · intro a b
    simpa using Nat.le_total a.lo b.lo

private theorem mem_sortedInput {iv : Interval} {ivs : List Interval} :
    iv ∈ sortedInput ivs ↔ iv ∈ ivs ∧ iv.lo < iv.hi := by
  simp [sortedInput, nonempty]

theorem mem_mergeIntervals_iff (x : Nat) (ivs : List Interval) :
    inUnion x (mergeIntervals ivs) ↔ inUnion x ivs := by
  have sweep : inUnion x (mergeIntervals ivs) ↔ inUnion x (sortedInput ivs) := by
    unfold mergeIntervals
    generalize he : sortedInput ivs = ordered
    cases ordered with
    | nil => rfl
    | cons first rest =>
      apply mergeSorted_union
      simpa only [he] using sortedInput_sorted ivs
  rw [sweep]
  constructor
  · rintro ⟨iv, hm, hx⟩
    exact ⟨iv, (mem_sortedInput.mp hm).1, hx⟩
  · rintro ⟨iv, hm, hx⟩
    exact ⟨iv, mem_sortedInput.mpr ⟨hm, Nat.lt_of_le_of_lt hx.1 hx.2⟩, hx⟩

private theorem mergeSorted_order {current : Interval} {rest : List Interval}
    (sorted : (current :: rest).Pairwise fun a b => a.lo ≤ b.lo)
    (nonEmpty : ∀ iv ∈ current :: rest, iv.lo < iv.hi) :
    (mergeSorted current rest).Pairwise (fun a b => a.hi < b.lo) ∧
      ∀ iv ∈ mergeSorted current rest, current.lo ≤ iv.lo ∧ iv.lo < iv.hi := by
  induction rest generalizing current with
  | nil => simpa [mergeSorted] using nonEmpty current (by simp)
  | cons next rest ih =>
    obtain ⟨lower, tailSorted⟩ := List.pairwise_cons.mp sorted
    by_cases ht : next.lo ≤ current.hi
    · rw [mergeSorted, ite_eq_left ht]
      exact ih
        (List.pairwise_cons.mpr ⟨fun iv hm => lower iv (List.mem_cons_of_mem _ hm),
          (List.pairwise_cons.mp tailSorted).2⟩)
        (by
          intro iv hm
          rcases List.mem_cons.mp hm with rfl | hm
          · exact Nat.lt_of_lt_of_le (nonEmpty current (by simp)) (Nat.le_max_left ..)
          · exact nonEmpty iv (List.mem_cons_of_mem _ (List.mem_cons_of_mem _ hm)))
    · obtain ⟨tailSeparated, tailBounds⟩ := ih tailSorted
        (fun iv hm => nonEmpty iv (List.mem_cons_of_mem _ hm))
      rw [mergeSorted, ite_eq_right ht, List.pairwise_cons]
      refine ⟨⟨fun iv hm => ?_, tailSeparated⟩, ?_⟩
      · exact Nat.lt_of_lt_of_le (Nat.lt_of_not_ge ht) (tailBounds iv hm).1
      · intro iv hm
        rcases List.mem_cons.mp hm with rfl | hm
        · exact ⟨Nat.le_refl _, nonEmpty iv (by simp)⟩
        · exact ⟨Nat.le_trans (lower next (by simp)) (tailBounds iv hm).1, (tailBounds iv hm).2⟩

/-- Strict separation and nonemptiness imply increasing lower endpoints. -/
theorem mergeIntervals_pairwise_disjoint_sorted (ivs : List Interval) :
    (mergeIntervals ivs).Pairwise (fun a b => a.hi < b.lo) ∧
    (mergeIntervals ivs).Pairwise (fun a b => a.lo < b.lo) ∧
    ∀ iv ∈ mergeIntervals ivs, iv.lo < iv.hi := by
  have hs := sortedInput_sorted ivs
  have hn : ∀ iv ∈ sortedInput ivs, iv.lo < iv.hi := fun _ hm => (mem_sortedInput.mp hm).2
  unfold mergeIntervals
  cases he : sortedInput ivs with
  | nil => simp
  | cons first rest =>
    rw [he] at hs hn
    obtain ⟨hp, hb⟩ := mergeSorted_order hs hn
    exact ⟨hp, hp.imp (fun sep => Nat.lt_of_le_of_lt (Interval.valid _) sep),
      fun iv hm => (hb iv hm).2⟩

def mergedLen (ivs : List Interval) : Nat :=
  (ivs.map fun iv => iv.hi - iv.lo).sum

private def intervalPoints (iv : Interval) : List Nat :=
  List.range' iv.lo (iv.hi - iv.lo)

private theorem mem_intervalPoints {x : Nat} {iv : Interval} :
    x ∈ intervalPoints iv ↔ inInterval x iv := by
  simp only [intervalPoints, List.mem_range', Nat.one_mul, inInterval]
  have hv := iv.valid
  constructor
  · rintro ⟨n, hn, rfl⟩
    omega
  · intro hx
    exact ⟨x - iv.lo, by omega, by omega⟩

private def points (ivs : List Interval) : List Nat :=
  ivs.flatMap intervalPoints

private theorem mem_points {x : Nat} {ivs : List Interval} :
    x ∈ points ivs ↔ inUnion x ivs := by
  simp only [points, List.mem_flatMap, mem_intervalPoints, inUnion]

private theorem length_points (ivs : List Interval) : (points ivs).length = mergedLen ivs := by
  induction ivs with
  | nil => rfl
  | cons iv ivs ih =>
    simp [points, mergedLen, intervalPoints]

private theorem nodup_intervalPoints (iv : Interval) : (intervalPoints iv).Nodup := by
  apply List.nodup_iff_pairwise_ne.mpr
  unfold intervalPoints
  apply List.pairwise_iff_getElem.mpr
  intro i j hi hj hij he
  simp only [List.getElem_range', Nat.one_mul] at he
  omega

private theorem nodup_points {ivs : List Interval}
    (h : ivs.Pairwise fun a b => a.hi < b.lo) : (points ivs).Nodup := by
  induction ivs with
  | nil => simp [points]
  | cons iv ivs ih =>
    obtain ⟨sep, tail⟩ := List.pairwise_cons.mp h
    change (intervalPoints iv ++ points ivs).Nodup
    rw [List.Nodup, List.pairwise_append]
    refine ⟨nodup_intervalPoints iv, ih tail, ?_⟩
    intro a ha b hb he
    subst b
    obtain ⟨other, hm, hx⟩ := mem_points.mp hb
    have := sep other hm
    have := (mem_intervalPoints.mp ha).2
    have := hx.1
    omega

def covered (ivs : List Interval) (x : Nat) : Bool :=
  ivs.any fun iv => decide (iv.lo ≤ x ∧ x < iv.hi)

theorem covered_iff {ivs : List Interval} {x : Nat} :
    covered ivs x = true ↔ inUnion x ivs := by
  simp [covered, List.any_eq_true, inUnion, inInterval]

/-- A bound at or above every right endpoint gives a duplicate-free universe of positions. -/
theorem mergedLen_eq_card_union (ivs : List Interval) (bound : Nat)
    (hBound : ∀ iv ∈ ivs, iv.hi ≤ bound) :
    mergedLen (mergeIntervals ivs) = ((List.range bound).filter (covered ivs)).length := by
  rw [← length_points]
  have hmem : ∀ x, x ∈ points (mergeIntervals ivs) ↔
      x ∈ (List.range bound).filter (covered ivs) := by
    intro x
    simp only [mem_points, mem_mergeIntervals_iff, List.mem_filter, List.mem_range, covered_iff]
    refine ⟨fun hu => ⟨?_, hu⟩, And.right⟩
    obtain ⟨iv, hm, hx⟩ := hu
    exact Nat.lt_of_lt_of_le hx.2 (hBound iv hm)
  have filteredNodup : ((List.range bound).filter (covered ivs)).Nodup :=
    List.nodup_range.filter _
  exact Nat.le_antisymm
    ((nodup_points (mergeIntervals_pairwise_disjoint_sorted ivs).1).length_le_of_subset
      (fun x h => (hmem x).mp h))
    (filteredNodup.length_le_of_subset (fun x h => (hmem x).mpr h))

/-- Each file has its own span union. Eligible positions carry both file and line IDs. -/
def coveredEligible {File : Type} (spans : File → List Interval) (eligible : List (File × Nat)) :
    List (File × Nat) :=
  eligible.filter fun (file, line) => covered (spans file) line

theorem mem_coveredEligible_iff {File : Type} (spans : File → List Interval)
    (eligible : List (File × Nat)) (position : File × Nat) :
    position ∈ coveredEligible spans eligible ↔
      position ∈ eligible ∧ inUnion position.2 (spans position.1) := by
  cases position
  simp [coveredEligible, covered_iff]

theorem eligible_coverage_bound {File : Type} (spans : File → List Interval)
    (eligible : List (File × Nat)) (h : eligible.Nodup) :
    (coveredEligible spans eligible).Nodup ∧
      0 ≤ (coveredEligible spans eligible).length ∧
      (coveredEligible spans eligible).length ≤ eligible.length :=
  ⟨h.filter _, Nat.zero_le _, List.length_filter_le ..⟩

end HookahFormal.Intervals
