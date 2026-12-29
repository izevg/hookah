import Std

namespace HookahFormal.CfgKleene

inductive CfgExpr where
  | atomTest
  | atomOther (name : String)
  | all (xs : List CfgExpr)
  | any (xs : List CfgExpr)
  | not (e : CfgExpr)

inductive Tri where
  | tFalse
  | tUnknown
  | tTrue
  deriving DecidableEq, Repr

def Tri.neg : Tri → Tri
  | .tFalse => .tTrue
  | .tUnknown => .tUnknown
  | .tTrue => .tFalse

def Tri.and : Tri → Tri → Tri
  | .tFalse, _ | _, .tFalse => .tFalse
  | .tTrue, value | value, .tTrue => value
  | .tUnknown, .tUnknown => .tUnknown

def Tri.or : Tri → Tri → Tri
  | .tTrue, _ | _, .tTrue => .tTrue
  | .tFalse, value | value, .tFalse => value
  | .tUnknown, .tUnknown => .tUnknown

/- Concrete evaluations fix the special test atom to false. -/
mutual
  def evalBool (env : String → Bool) : CfgExpr → Bool
    | .atomTest => false
    | .atomOther name => env name
    | .all xs => evalBoolList env true xs
    | .any xs => evalBoolList env false xs
    | .not e => !(evalBool env e)
  termination_by structural e => e

  private def evalBoolList (env : String → Bool) (all : Bool) : List CfgExpr → Bool
    | [] => all
    | x :: xs =>
      if all then evalBool env x && evalBoolList env all xs
      else evalBool env x || evalBoolList env all xs
  termination_by structural xs => xs
end

/- Fuel counts compound levels. The atomic test case precedes the fuel guard. -/
mutual
  def evalKleene (fuel : Nat) : CfgExpr → Tri
    | .atomTest => .tFalse
    | .atomOther _ => .tUnknown
    | .all xs => match fuel with
      | 0 => .tUnknown
      | n + 1 => evalKleeneList n true xs
    | .any xs => match fuel with
      | 0 => .tUnknown
      | n + 1 => evalKleeneList n false xs
    | .not e => match fuel with
      | 0 => .tUnknown
      | n + 1 => (evalKleene n e).neg
  termination_by structural e => e

  private def evalKleeneList (fuel : Nat) (all : Bool) : List CfgExpr → Tri
    | [] => if all then .tTrue else .tFalse
    | x :: xs =>
      if all then (evalKleene fuel x).and (evalKleeneList fuel all xs)
      else (evalKleene fuel x).or (evalKleeneList fuel all xs)
  termination_by structural xs => xs
end

private def Agrees : Tri → Bool → Prop
  | .tFalse, b => b = false
  | .tUnknown, _ => True
  | .tTrue, b => b = true

private theorem agrees_neg {t b} (h : Agrees t b) : Agrees t.neg (!b) := by
  cases t <;> cases b <;> simp_all [Agrees, Tri.neg]

private theorem agrees_and {t u b c} (h : Agrees t b) (j : Agrees u c) :
    Agrees (t.and u) (b && c) := by
  cases t <;> cases u <;> cases b <;> cases c <;> simp_all [Agrees, Tri.and]

private theorem agrees_or {t u b c} (h : Agrees t b) (j : Agrees u c) :
    Agrees (t.or u) (b || c) := by
  cases t <;> cases u <;> cases b <;> cases c <;> simp_all [Agrees, Tri.or]

mutual
  private theorem eval_agrees (env : String → Bool) (fuel : Nat) (e : CfgExpr) :
      Agrees (evalKleene fuel e) (evalBool env e) := by
    cases e with
    | atomTest => rfl
    | atomOther => trivial
    | all xs =>
      cases fuel with
      | zero => trivial
      | succ n => exact evalList_agrees env n true xs
    | any xs =>
      cases fuel with
      | zero => trivial
      | succ n => exact evalList_agrees env n false xs
    | not e =>
      cases fuel with
      | zero => trivial
      | succ n => exact agrees_neg (eval_agrees env n e)
  termination_by structural e

  private theorem evalList_agrees (env : String → Bool) (fuel : Nat) (all : Bool)
      (xs : List CfgExpr) : Agrees (evalKleeneList fuel all xs) (evalBoolList env all xs) := by
    cases xs with
    | nil => cases all <;> rfl
    | cons x xs =>
      have head := eval_agrees env fuel x
      have tail := evalList_agrees env fuel all xs
      cases all with
      | false => exact agrees_or head tail
      | true => exact agrees_and head tail
  termination_by structural xs
end

theorem evalKleene_sound_true (env : String → Bool) (fuel : Nat) (e : CfgExpr)
    (h : evalKleene fuel e = .tTrue) : evalBool env e = true := by
  simpa only [h, Agrees] using eval_agrees env fuel e

theorem evalKleene_sound_false (env : String → Bool) (fuel : Nat) (e : CfgExpr)
    (h : evalKleene fuel e = .tFalse) : evalBool env e = false := by
  simpa only [h, Agrees] using eval_agrees env fuel e

theorem evalKleene_test_always_false (fuel : Nat) : evalKleene fuel .atomTest = .tFalse := rfl

/-- Filtering items by definitive false keeps each concretely enabled item in order. -/
def retainItems {α : Type} (fuel : Nat) (predicate : α → CfgExpr) (items : List α) : List α :=
  items.filter fun item => evalKleene fuel (predicate item) != .tFalse

theorem removal_preserves_non_test_code {α : Type} (env : String → Bool) (fuel : Nat)
    (predicate : α → CfgExpr) (items : List α) (item : α) (hItem : item ∈ items)
    (hEnabled : evalBool env (predicate item) = true) :
    item ∈ retainItems fuel predicate items := by
  apply List.mem_filter.mpr
  refine ⟨hItem, bne_iff_ne.mpr ?_⟩
  intro h
  rw [evalKleene_sound_false env fuel (predicate item) h] at hEnabled
  contradiction

end HookahFormal.CfgKleene
