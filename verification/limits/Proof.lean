module
prelude
public import Expected
import Anneal.MirWp
import Anneal.InitLemmas

namespace Proof

open Spec Trusted.MirAst Trusted.MirSemantics Anneal.MirWp Anneal.InitLemmas

private theorem bound (a cap : Word) :
    decide (number a ≤ number cap) = true ↔ a.bits.toNat ≤ cap.bits.toNat :=
  Iff.trans ⟨of_decide_eq_true, decide_eq_true⟩ (int_ofNat_le_iff _ _)

private theorem withinLimits : Spec.withinLimits := by
  have all : ∀ a b c x y z, required a b c x y z = true ↔
      (a.bits.toNat ≤ x.bits.toNat ∧ b.bits.toNat ≤ y.bits.toNat) ∧
        c.bits.toNat ≤ z.bits.toNat := by
    intro a b c x y z
    unfold required
    rw [bool_and_iff, bool_and_iff, bound, bound, bound]
  exact ⟨all, fun a b c => (all a b c a b c).mpr
    ⟨⟨Nat.le_refl _, Nat.le_refl _⟩, Nat.le_refl _⟩⟩

private theorem word (w : Word) : checkVal w.val (.int .i64 false) = true :=
  checkVal_int_iff.mpr ⟨w.bits, rfl, w.valid⟩

private theorem cons {v : Val} {vs : List Val} {t : MirTy} {ts : List MirTy}
    (head : checkVal v t = true) (tail : checkArgsMatch vs ts = true) :
    checkArgsMatch (v :: vs) (t :: ts) = true :=
  checkArgsMatch_cons_iff.mpr ⟨v, vs, rfl, head, tail⟩

private theorem admitted (a b c x y z : Word) :
    ValidEntryArgs Captured.body_0 (Spec.request a b c x y z).args := by
  change checkArgsMatch [a.val, b.val, c.val, x.val, y.val, z.val]
    [.int .i64 false, .int .i64 false, .int .i64 false,
      .int .i64 false, .int .i64 false, .int .i64 false] = true
  exact cons (word a) (cons (word b) (cons (word c)
    (cons (word x) (cons (word y) (cons (word z) rfl)))))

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

-- Each pair of writes below is the measured count and its own cap.
private theorem execution (a b c x y z : Word) :
    execProg (entryProgForBody Captured.program 0) 40
      (Spec.request a b c x y z)
      (fun result => result = Spec.reply a b c x y z) := by
  have init := initState_entryProgForBody (p := Captured.program) (defId := 0)
    rfl rfl (admitted a b c x y z)
  dsimp only [Spec.request] at init
  unfold execProg Spec.request
  rw [init]
  change Runs Captured.body_0 40 (Spec.request a b c x y z).args
    (.bool (Spec.required a b c x y z))
  unfold Runs Spec.required
  rw [← asNumber a, ← asNumber b, ← asNumber c, ← asNumber x, ← asNumber y, ← asNumber z]
  -- Incomplete record.
  refine advance rfl (advance rfl (advance rfl ?_))
  refine store a rfl rfl ?_
  refine advance rfl ?_
  refine store x rfl rfl ?_
  -- Unread application data.
  refine advance rfl (advance rfl (advance rfl ?_))
  refine advance rfl (advance rfl ?_)
  refine store b rfl rfl ?_
  refine advance rfl ?_
  refine store y rfl rfl ?_
  -- Pending TLS output.
  refine advance rfl (advance rfl (advance rfl ?_))
  refine advance rfl (advance rfl (advance rfl ?_))
  refine advance rfl (advance rfl ?_)
  refine store c rfl rfl ?_
  refine advance rfl ?_
  refine store z rfl rfl ?_
  exact unchanged _

private theorem correct (a b c x y z : Word) :
    Spec.correct Captured.program Captured.body_0 a b c x y z := by
  have ⟨_, behavior, terminates, post⟩ :=
    spec_and_behavior_of_wp_eq (wpProg_of_execProg (execution a b c x y z))
  exact ⟨admitted a b c x y z, post _ rfl, terminates, behavior⟩

private theorem asWord {v : Val} (ok : checkVal v (.int .i64 false) = true) :
    ∃ w : Word, v = w.val := by
  have ⟨bits, same, fit⟩ := checkVal_int_iff.mp ok
  exact ⟨⟨bits, fit⟩, same⟩

private theorem safe (args : List Val) (valid : ValidEntryArgs Captured.body_0 args) :
    WellFormed (entryProgForBody Captured.program 0) { args := args } := by
  have h : checkArgsMatch args [.int .i64 false, .int .i64 false, .int .i64 false,
      .int .i64 false, .int .i64 false, .int .i64 false] = true := valid
  have ⟨v, t, e1, hv, ht⟩ := checkArgsMatch_cons_iff.mp h
  have ⟨w, u, e2, hw, hu⟩ := checkArgsMatch_cons_iff.mp ht
  have ⟨r, l, e3, hr, hl⟩ := checkArgsMatch_cons_iff.mp hu
  have ⟨i, k, e4, hi, hk⟩ := checkArgsMatch_cons_iff.mp hl
  have ⟨j, m, e5, hj, hm⟩ := checkArgsMatch_cons_iff.mp hk
  have ⟨s, n, e6, hs, hn⟩ := checkArgsMatch_cons_iff.mp hm
  have ⟨a, ea⟩ := asWord hv
  have ⟨b, eb⟩ := asWord hw
  have ⟨c, ec⟩ := asWord hr
  have ⟨x, ex⟩ := asWord hi
  have ⟨y, ey⟩ := asWord hj
  have ⟨z, ez⟩ := asWord hs
  rw [e1, e2, e3, e4, e5, e6, checkArgsMatch_nil_iff.mp hn, ea, eb, ec, ex, ey, ez]
  exact (correct a b c x y z).2.1.1

public theorem verify : Expected.claim := by
  refine ⟨rfl, rfl, rfl, rfl, rfl, rfl, ?_, ?_⟩
  · intro id body found
    cases id with
    | zero =>
      have same : Captured.body_0 = body := Option.some.inj found
      subst body
      exact ⟨found, rfl, fun args valid _ => safe args valid⟩
    | succ _ => cases found
  · exact ⟨withinLimits, Captured.body_0, Captured.body_0.locals.drop 7,
      rfl, rfl, rfl, rfl, correct⟩

end Proof
