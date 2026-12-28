module
prelude
public import Expected
import Anneal.MirWp
import Anneal.InitLemmas

namespace Proof

open Spec Trusted.MirAst Trusted.MirSemantics Anneal.MirWp Anneal.InitLemmas

private theorem below (a cap : Word) :
    decide (number a < number cap) = true ↔ a.bits.toNat.succ ≤ cap.bits.toNat :=
  Iff.trans ⟨of_decide_eq_true, decide_eq_true⟩ (int_ofNat_le_iff _ _)

private theorem fresh : Spec.fresh := by
  intro i n a k
  unfold required
  rw [bool_and_iff, below, below]

private theorem word (w : Word) : checkVal w.val (.int .i64 false) = true :=
  checkVal_int_iff.mpr ⟨w.bits, rfl, w.valid⟩

private theorem cons {v : Val} {vs : List Val} {t : MirTy} {ts : List MirTy}
    (head : checkVal v t = true) (tail : checkArgsMatch vs ts = true) :
    checkArgsMatch (v :: vs) (t :: ts) = true :=
  checkArgsMatch_cons_iff.mpr ⟨v, vs, rfl, head, tail⟩

private theorem admitted (a b c d : Word) :
    ValidEntryArgs Captured.body_0 (Spec.request a b c d).args := by
  change checkArgsMatch [a.val, b.val, c.val, d.val]
    [.int .i64 false, .int .i64 false, .int .i64 false, .int .i64 false] = true
  exact cons (word a) (cons (word b) (cons (word c) (cons (word d) rfl)))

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

-- Evaluate the two strict comparisons without assuming that the next release
-- is adjacent or that either sequence can be incremented without overflow.
private theorem execution (a b c d : Word) :
    execProg (entryProgForBody Captured.program 0) 32
      (Spec.request a b c d)
      (fun result => result = Spec.reply a b c d) := by
  have init := initState_entryProgForBody (p := Captured.program) (defId := 0)
    rfl rfl (admitted a b c d)
  dsimp only [Spec.request] at init
  unfold execProg Spec.request
  rw [init]
  change Runs Captured.body_0 32 (Spec.request a b c d).args
    (.bool (Spec.required a b c d))
  unfold Runs Spec.required
  rw [← asNumber a, ← asNumber b, ← asNumber c, ← asNumber d]
  refine advance rfl (advance rfl ?_)
  refine store a rfl rfl ?_
  refine advance rfl ?_
  refine store b rfl rfl ?_
  refine advance rfl (advance rfl (advance rfl ?_))
  refine advance rfl (advance rfl ?_)
  refine store c rfl rfl ?_
  refine advance rfl ?_
  refine store d rfl rfl ?_
  exact unchanged _

private theorem correct (a b c d : Word) :
    Spec.correct Captured.program Captured.body_0 a b c d := by
  have ⟨_, behavior, terminates, post⟩ :=
    spec_and_behavior_of_wp_eq (wpProg_of_execProg (execution a b c d))
  exact ⟨admitted a b c d, post _ rfl, terminates, behavior⟩

private theorem asWord {v : Val} (ok : checkVal v (.int .i64 false) = true) :
    ∃ w : Word, v = w.val := by
  have ⟨bits, same, fit⟩ := checkVal_int_iff.mp ok
  exact ⟨⟨bits, fit⟩, same⟩

private theorem safe (args : List Val) (valid : ValidEntryArgs Captured.body_0 args) :
    WellFormed (entryProgForBody Captured.program 0) { args := args } := by
  have h : checkArgsMatch args [.int .i64 false, .int .i64 false, .int .i64 false,
      .int .i64 false] = true := valid
  have ⟨v, t, e1, hv, ht⟩ := checkArgsMatch_cons_iff.mp h
  have ⟨w, u, e2, hw, hu⟩ := checkArgsMatch_cons_iff.mp ht
  have ⟨r, l, e3, hr, hl⟩ := checkArgsMatch_cons_iff.mp hu
  have ⟨i, k, e4, hi, hk⟩ := checkArgsMatch_cons_iff.mp hl
  have ⟨a, ea⟩ := asWord hv
  have ⟨b, eb⟩ := asWord hw
  have ⟨c, ec⟩ := asWord hr
  have ⟨d, ed⟩ := asWord hi
  rw [e1, e2, e3, e4, checkArgsMatch_nil_iff.mp hk, ea, eb, ec, ed]
  exact (correct a b c d).2.1.1

public theorem verify : Expected.claim := by
  refine ⟨rfl, rfl, rfl, rfl, rfl, rfl, ?_, ?_⟩
  · intro id body found
    cases id with
    | zero =>
      have same : Captured.body_0 = body := Option.some.inj found
      subst body
      exact ⟨found, rfl, fun args valid _ => safe args valid⟩
    | succ _ => cases found
  · exact ⟨fresh, Captured.body_0, Captured.body_0.locals.drop 5,
      rfl, rfl, rfl, rfl, correct⟩

end Proof
