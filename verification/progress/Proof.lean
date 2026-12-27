module
prelude
public import Expected
import Anneal.MirWp
import Anneal.InitLemmas

namespace Proof

open Spec Trusted.MirAst Trusted.MirSemantics Anneal.MirWp Anneal.InitLemmas

private def output : EnumTy :=
  (match Captured.body_0.locals with
   | .bool :: .enum t :: _ => some t
   | _ => none).get (by decide)

private theorem atZero (w : Word) : (number w == 0) = true ↔ w.bits.toNat = 0 := by
  unfold number
  cases w.bits.toNat with
  | zero => exact ⟨fun _ => rfl, fun _ => rfl⟩
  | succ n =>
    constructor
    · intro h
      change false = true at h
      cases h
    · intro h
      cases h

private theorem pastZero (w : Word) : (number w != 0) = true ↔ w.bits.toNat ≠ 0 := by
  change (!(number w == 0)) = true ↔ _
  constructor
  · intro h eq
    rw [(atZero w).mpr eq] at h
    cases h
  · intro h
    rw [bool_eq_false_of_ne_true (fun eq => h ((atZero w).mp eq))]
    rfl

private theorem progress : Spec.progress := by
  intro a b c
  refine ⟨?_, ?_, ?_, rfl⟩
  · change ((number a == 0) || (number b != 0)) = true ↔ _
    rw [bool_or_eq_true_iff, atZero, pastZero]
  · change ((number a != 0) && (number b == 0)) = true ↔ _
    rw [bool_and_iff, pastZero, atZero]
  · have ge : decide (number a ≥ number c) = true ↔ c.bits.toNat ≤ a.bits.toNat :=
      Iff.trans ⟨of_decide_eq_true, decide_eq_true⟩ (int_ofNat_le_iff _ _)
    change (decide (number a ≥ number c) && (number b == 0)) = true ↔ _
    rw [bool_and_iff, ge, atZero]

private theorem word (w : Word) : checkVal w.val (.int .i64 false) = true :=
  checkVal_int_iff.mpr ⟨w.bits, rfl, w.valid⟩

private theorem cons {v : Val} {vs : List Val} {t : MirTy} {ts : List MirTy}
    (head : checkVal v t = true) (tail : checkArgsMatch vs ts = true) :
    checkArgsMatch (v :: vs) (t :: ts) = true :=
  checkArgsMatch_cons_iff.mpr ⟨v, vs, rfl, head, tail⟩

private theorem admitted (kind : Kind) (a b c : Word) :
    ValidEntryArgs Captured.body_0 (Spec.request output kind a b c).args := by
  change checkArgsMatch [.enumVal output (tag kind), a.val, b.val, c.val]
    [.enum output, .int .i64 false, .int .i64 false, .int .i64 false] = true
  exact cons (by cases kind <;> rfl) (cons (word a) (cons (word b) (cons (word c) rfl)))

private theorem asNumber (w : Word) :
    decodeScalar ⟨.i64, false, w.bits⟩ = number w := by
  change Int.ofNat (truncateBits .i64 w.bits).toNat = number w
  rw [w.valid]
  rfl

-- The compiler first copies the inputs into temporary u64 locals. Prove
-- each write is well typed before continuing the symbolic execution.
private theorem advance {s t : State} {n : Nat} {out : Val}
    (step : evalStep (bodyProg Captured.body_0) 0 s = .step t)
    (rest : RunsFrom Captured.body_0 n t out) :
    RunsFrom Captured.body_0 (n + 1) s out := by
  dsimp only [RunsFrom, execState, execOutcomeState, Anneal.Framework.StepWp.execStepOutcome]
  rw [Anneal.Framework.StepWp.execStepPred_succ_iff, step]
  exact rest

private theorem store (w : Word) {s t : State} {n : Nat} {out : Val}
    (read : EvalAssignVal Captured.body_0 s w.val)
    (write : EvalAssignWith Captured.body_0 s w.val t)
    (rest : RunsFrom Captured.body_0 n t out) :
    RunsFrom Captured.body_0 (n + 1) s out := by
  let low : BitVec 64 := bvExtractLsb 63 0 w.bits
  have eq : w.val = .scalar ⟨.i64, false, bvZeroExtend 128 low⟩ :=
    congrArg (fun x => Val.scalar ⟨.i64, false, x⟩) w.valid.symm
  rw [eq] at read write
  exact advance (step_u64Use low read write) rest

private theorem unchanged (v : Bool) :
    TerminalOut.returned ⟨.bool v, ⟨[]⟩⟩ = .returned ⟨.bool v, ⟨[]⟩⟩ := rfl

-- Branch on provenance, keeping all three unsigned fields symbolic.
private theorem execution (kind : Kind) (a b c : Word) :
    execProg (entryProgForBody Captured.program 0) 32
      (Spec.request output kind a b c)
      (fun result => result = Spec.reply kind a b c) := by
  have init := initState_entryProgForBody (p := Captured.program) (defId := 0)
    rfl rfl (admitted kind a b c)
  dsimp only [Spec.request] at init
  unfold execProg Spec.request
  rw [init]
  change Runs Captured.body_0 32 (Spec.request output kind a b c).args
    (.bool (Spec.required kind a b c))
  unfold Runs Spec.required
  rw [← asNumber a, ← asNumber b, ← asNumber c]
  cases kind with
  | application =>
    refine advance rfl (advance rfl (advance rfl ?_))
    refine advance rfl (advance rfl ?_)
    refine store a rfl rfl ?_
    refine advance rfl (advance rfl (advance rfl ?_))
    refine advance rfl ?_
    refine store b rfl rfl ?_
    exact unchanged _
  | request =>
    refine advance rfl (advance rfl (advance rfl ?_))
    refine advance rfl (advance rfl ?_)
    refine store a rfl rfl ?_
    refine advance rfl (advance rfl (advance rfl ?_))
    refine advance rfl ?_
    refine store b rfl rfl ?_
    exact unchanged _
  | reply =>
    refine advance rfl (advance rfl (advance rfl ?_))
    refine advance rfl (advance rfl ?_)
    refine store a rfl rfl ?_
    refine advance rfl ?_
    refine store c rfl rfl ?_
    refine advance rfl (advance rfl (advance rfl ?_))
    refine advance rfl (advance rfl ?_)
    refine store b rfl rfl ?_
    exact unchanged _
  | unsupported => exact unchanged _

private theorem correct (kind : Kind) (a b c : Word) :
    Spec.correct Captured.program Captured.body_0 output kind a b c := by
  have ⟨_, behavior, terminates, post⟩ :=
    spec_and_behavior_of_wp_eq (wpProg_of_execProg (execution kind a b c))
  exact ⟨admitted kind a b c, post _ rfl, terminates, behavior⟩

private theorem asWord {v : Val} (ok : checkVal v (.int .i64 false) = true) :
    ∃ w : Word, v = w.val := by
  have ⟨bits, same, fit⟩ := checkVal_int_iff.mp ok
  exact ⟨⟨bits, fit⟩, same⟩

private theorem asKind {v : Val} (ok : checkVal v (.enum output) = true) :
    ∃ kind, v = .enumVal output (tag kind) := by
  have ⟨⟨i, bound⟩, eq⟩ : ∃ idx : Fin 4, v = .enumVal output idx.val :=
    (checkVal_enum_iff.mp ok).2
  cases i with
  | zero => exact ⟨.application, eq⟩
  | succ i =>
    cases i with
    | zero => exact ⟨.request, eq⟩
    | succ i =>
      cases i with
      | zero => exact ⟨.reply, eq⟩
      | succ i =>
        cases i with
        | zero => exact ⟨.unsupported, eq⟩
        | succ i => exact False.elim (Nat.not_lt_zero i
            (Nat.lt_of_succ_lt_succ (Nat.lt_of_succ_lt_succ
              (Nat.lt_of_succ_lt_succ (Nat.lt_of_succ_lt_succ bound)))))

private theorem safe (args : List Val) (valid : ValidEntryArgs Captured.body_0 args) :
    WellFormed (entryProgForBody Captured.program 0) { args := args } := by
  have h : checkArgsMatch args
    [.enum output, .int .i64 false, .int .i64 false, .int .i64 false] = true := valid
  have ⟨r, t, e1, hr, ht⟩ := checkArgsMatch_cons_iff.mp h
  have ⟨v, u, e2, hv, hu⟩ := checkArgsMatch_cons_iff.mp ht
  have ⟨w, l, e3, hw, hl⟩ := checkArgsMatch_cons_iff.mp hu
  have ⟨x, k, e4, hx, hk⟩ := checkArgsMatch_cons_iff.mp hl
  have ⟨kind, ek⟩ := asKind hr
  have ⟨a, ea⟩ := asWord hv
  have ⟨b, eb⟩ := asWord hw
  have ⟨c, ec⟩ := asWord hx
  rw [e1, e2, e3, e4, checkArgsMatch_nil_iff.mp hk, ek, ea, eb, ec]
  exact (correct kind a b c).2.1.1

public theorem verify : Expected.claim := by
  refine ⟨rfl, rfl, rfl, rfl, rfl, rfl, ?_, ?_⟩
  · intro id body found
    cases id with
    | zero =>
      have same : Captured.body_0 = body := Option.some.inj found
      subst body
      exact ⟨found, rfl, fun args valid _ => safe args valid⟩
    | succ _ => cases found
  · exact ⟨progress, Captured.body_0, output, Captured.body_0.locals.drop 5,
      rfl, rfl, rfl, rfl, rfl, correct⟩

end Proof
