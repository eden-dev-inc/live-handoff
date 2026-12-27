module
prelude
public import Expected
import Anneal.MirWp

namespace Proof

open Spec Trusted.MirAst Trusted.MirSemantics Anneal.MirWp

private def rule : EnumTy :=
  (match Captured.body_0.locals with
   | .bool :: .enum t :: _ => some t
   | _ => none).get (by decide)

private theorem word (w : Word) : checkVal w.val (.int .i64 false) = true :=
  checkVal_int_iff.mpr ⟨w.bits, rfl, w.valid⟩

private theorem cons {v : Val} {vs : List Val} {t : MirTy} {ts : List MirTy}
    (head : checkVal v t = true) (tail : checkArgsMatch vs ts = true) :
    checkArgsMatch (v :: vs) (t :: ts) = true :=
  checkArgsMatch_cons_iff.mpr ⟨v, vs, rfl, head, tail⟩

private theorem admitted (next : Bool) (a b c d : Word) :
    ValidEntryArgs Captured.body_0 (Spec.request rule next a b c d).args := by
  change checkArgsMatch [.enumVal rule (if next then 1 else 0), a.val, b.val, c.val, d.val]
    [.enum rule, .int .i64 false, .int .i64 false, .int .i64 false, .int .i64 false] = true
  exact cons (by cases next <;> rfl) (cons (word a) (cons (word b) (cons (word c) (cons (word d) rfl))))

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

-- Evaluate both compiler paths with symbolic u64 inputs. Boolean conjunction
-- combines the ID and profile results without a data-dependent branch.
private theorem execution (next : Bool) (a b c d : Word) :
    execProg (entryProgForBody Captured.program 0) 32
      (Spec.request rule next a b c d)
      (fun result => result = Spec.reply next a b c d) := by
  have init := initState_entryProgForBody (p := Captured.program) (defId := 0)
    rfl rfl (admitted next a b c d)
  dsimp only [Spec.request] at init
  unfold execProg Spec.request
  rw [init]
  change Runs Captured.body_0 32 (Spec.request rule next a b c d).args
    (.bool (Spec.required next a b c d))
  unfold Runs Spec.required
  rw [← asNumber a, ← asNumber b, ← asNumber c, ← asNumber d]
  cases next <;> (
    -- Select the rule, then load the two IDs.
    refine advance rfl ?_
    refine advance rfl ?_
    refine advance rfl ?_
    refine advance rfl ?_
    refine advance rfl ?_
    refine store c rfl rfl ?_
    refine advance rfl ?_
    refine store a rfl rfl ?_
    -- Compare the IDs, join the branches and load both profiles.
    refine advance rfl ?_
    refine advance rfl ?_
    refine advance rfl ?_
    refine advance rfl ?_
    refine advance rfl ?_
    refine advance rfl ?_
    refine advance rfl ?_
    refine advance rfl ?_
    refine store d rfl rfl ?_
    refine advance rfl ?_
    refine store b rfl rfl ?_
    exact unchanged _)

private theorem correct (next : Bool) (a b c d : Word) :
    Spec.correct Captured.program Captured.body_0 rule next a b c d := by
  have ⟨_, behavior, terminates, post⟩ :=
    spec_and_behavior_of_wp_eq (wpProg_of_execProg (execution next a b c d))
  exact ⟨admitted next a b c d, post _ rfl, terminates, behavior⟩

private theorem asWord {v : Val} (ok : checkVal v (.int .i64 false) = true) :
    ∃ w : Word, v = w.val := by
  have ⟨bits, same, fit⟩ := checkVal_int_iff.mp ok
  exact ⟨⟨bits, fit⟩, same⟩

private theorem asRule {v : Val} (ok : checkVal v (.enum rule) = true) :
    ∃ b : Bool, v = .enumVal rule (if b then 1 else 0) := by
  have ⟨⟨i, bound⟩, eq⟩ : ∃ idx : Fin 2, v = .enumVal rule idx.val :=
    (checkVal_enum_iff.mp ok).2
  cases i with
  | zero => exact ⟨false, eq⟩
  | succ i =>
    cases i with
    | zero => exact ⟨true, eq⟩
    | succ i => exact False.elim (Nat.not_lt_zero i
        (Nat.lt_of_succ_lt_succ (Nat.lt_of_succ_lt_succ bound)))

private theorem safe (args : List Val) (valid : ValidEntryArgs Captured.body_0 args) :
    WellFormed (entryProgForBody Captured.program 0) { args := args } := by
    have h : checkArgsMatch args
      [.enum rule, .int .i64 false, .int .i64 false, .int .i64 false, .int .i64 false] = true :=
        valid
    have ⟨r, t, eq, hr, ht⟩ := checkArgsMatch_cons_iff.mp h
    have ⟨v, u, e1, hv, hu⟩ := checkArgsMatch_cons_iff.mp ht
    have ⟨w, l, e2, hw, hl⟩ := checkArgsMatch_cons_iff.mp hu
    have ⟨x, k, e3, hx, hk⟩ := checkArgsMatch_cons_iff.mp hl
    have ⟨y, j, e4, hy, hj⟩ := checkArgsMatch_cons_iff.mp hk
    have ⟨next, er⟩ := asRule hr
    have ⟨a, ea⟩ := asWord hv
    have ⟨b, eb⟩ := asWord hw
    have ⟨c, ec⟩ := asWord hx
    have ⟨d, ed⟩ := asWord hy
    rw [eq, e1, e2, e3, e4, checkArgsMatch_nil_iff.mp hj, er, ea, eb, ec, ed]
    exact (correct next a b c d).2.1.1

public theorem verify : Expected.claim := by
  refine ⟨rfl, rfl, rfl, rfl, rfl, rfl, ?_, ?_⟩
  · intro id body found
    cases id with
    | zero =>
      have same : Captured.body_0 = body := Option.some.inj found
      subst body
      exact ⟨found, rfl, fun args valid _ => safe args valid⟩
    | succ _ => cases found
  · exact ⟨Captured.body_0, rule, Captured.body_0.locals.drop 6,
      rfl, rfl, rfl, rfl, rfl, correct⟩

end Proof
