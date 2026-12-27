module
prelude
public import Expected
import Anneal.MirWp
import Anneal.MirWp.V2ReturnMem

namespace Proof

open Spec

private theorem preserved {id h p clients} (run : During id h p clients) :
    clients id = Member.mk h true := by
  induction run with
  | start current => exact current
  | control _ _ ih => exact ih
  | @request p clients who selection _ ih =>
    unfold replace
    cases Decidable.em (id = who) with
    | inl same =>
      subst who
      rw [ite_eq_left rfl, ih]
      rfl
    | inr diff => rw [ite_eq_right diff]; exact ih
  | other _ _ diff _ ih =>
    unfold replace
    rw [ite_eq_right diff]
    exact ih

private theorem stable : Spec.stable := by
  have slow : During 0 .source .ready pair := .start rfl
  have moving : During 0 .source .rolling moved :=
    .request 1 target (.control .rolling slow)
  have fast : During 1 .candidate .rolling moved := .start rfl
  refine ⟨?_, fun _ _ _ _ run => preserved run, ?_,
    .control .rolledBack (.control .unhealthy moving), rfl, rfl,
    .control .rolledBack (.control .unhealthy fast)⟩
  · intro p s h
    rfl
  · intro s h
    exact ⟨rfl, rfl, rfl, rfl, rfl⟩

open Trusted.MirAst Trusted.MirSemantics Anneal.MirWp

-- Read the compiler's two enum identities from the captured signature.
private def signature : Option (EnumTy × EnumTy) :=
  match Captured.body_0.locals with
  | .enum result :: .enum state :: .bool :: .bool :: .bool :: .bool :: _ => some (state, result)
  | _ => none

private abbrev stateTy := (signature.get (by decide)).1
private abbrev decisionTy := (signature.get (by decide)).2

-- The transfer decision cannot alter caller memory. Profile v2 carries
-- it through execution even though the arguments are all values.
private theorem unchanged (mem : CallerMemory) (valid : validCallerMemory mem = true)
    (tag : Nat) (locals : List LocalSlot) :
    TerminalOut.returned ⟨.enumVal decisionTy tag,
      extractReturnMemoryV2 mem (entryMemoryWithCaller mem) locals⟩ =
        .returned ⟨.enumVal decisionTy tag, mem⟩ := by
  rw [extractReturnMemoryV2_entry_eq locals valid]

-- Evaluate the captured Rust control flow for every variant and outcome.
-- The bound is used by the execution certificate, not the specification.
private theorem execution (mem : CallerMemory) (valid : validCallerMemory mem = true)
    (mode : Mode) (busy named bucket group : Bool) :
    execProgV2 (entryProgForBody Captured.program 0) 32
      (Spec.request mem stateTy mode busy named bucket group)
      (fun result => result = Spec.reply mem decisionTy mode busy named bucket group) := by
  unfold execProgV2 initStateV2
  dsimp only [Spec.request]
  simp only [valid]
  cases mode <;> cases busy <;> cases named <;> cases bucket <;> cases group <;> exact unchanged mem valid _ _

private theorem correct (mem : CallerMemory) (valid : validCallerMemory mem = true)
    (mode : Mode) (busy named bucket group : Bool) :
    Spec.correct Captured.program mem stateTy decisionTy mode busy named bucket group := by
  have ⟨post, terminates, _, returned, eq⟩ :=
    wellFormed_and_spec_of_execV2 (entryProgForBody Captured.program 0)
      (Spec.request mem stateTy mode busy named bucket group) 32
      (fun result => result = Spec.reply mem decisionTy mode busy named bucket group)
      (execution mem valid mode busy named bucket group)
  exact ⟨post, terminates, eq ▸ returned⟩

-- Reduce the entry check to Anneal's scalar reflection lemmas.
private theorem decode {v : Val} {rest : List Val} {ty : MirTy} {tys : List MirTy}
    (h : checkArgsMatchV2 (v :: rest) (ty :: tys) = true) :
    checkValV2 v ty = true ∧ checkArgsMatchV2 rest tys = true := by
  change (checkValV2 v ty && checkArgsMatchV2 rest tys) = true at h
  cases hv : checkValV2 v ty with
  | false => rw [hv] at h; cases h
  | true => rw [hv] at h; exact ⟨rfl, h⟩

private theorem boolean (v : Val) (h : checkValV2 v .bool = true) :
    ∃ b, v = .bool b := by
  cases v with
  | bool b => exact ⟨b, rfl⟩
  | boxPtr _ len => cases len <;> cases h
  | optionVal value => cases value <;> cases h
  | _ => cases h

private theorem stateArg (v : Val) (h : checkValV2 v (.enum stateTy) = true) :
    ∃ c, v = .enumVal stateTy (Spec.tag c) := by
  cases v with
  | enumVal ty n =>
    have hv : checkVal (.enumVal ty n) (.enum stateTy) = true := h
    have ⟨⟨i, bound⟩, eq⟩ : ∃ idx : Fin 4, Val.enumVal ty n = .enumVal stateTy idx.val :=
      (checkVal_enum_iff.mp hv).2
    cases i with
    | zero => exact ⟨.source, eq⟩
    | succ i =>
      have bound := Nat.lt_of_succ_lt_succ bound
      cases i with
      | zero => exact ⟨.rolling, eq⟩
      | succ i =>
        have bound := Nat.lt_of_succ_lt_succ bound
        cases i with
        | zero => exact ⟨.paused, eq⟩
        | succ i =>
          have bound := Nat.lt_of_succ_lt_succ bound
          cases i with
          | zero => exact ⟨.closed, eq⟩
          | succ i =>
            have bound := Nat.lt_of_succ_lt_succ bound
            exact False.elim (Nat.not_lt_zero i bound)
  | boxPtr _ len => cases len <;> cases h
  | optionVal value => cases value <;> cases h
  | _ => cases h

private theorem safe (q : Query) (valid : ValidEntryArgsV2 Captured.body_0 q) :
    WellFormedV2 (entryProgForBody Captured.program 0) q := by
  cases q with
  | mk args mem =>
    have hm : validCallerMemory mem = true := valid.1
    have h : checkArgsMatchV2 args [.enum stateTy, .bool, .bool, .bool, .bool] = true := valid.2.1
    cases args with
    | nil => cases h
    | cons v1 tail1 =>
      have ⟨hv1, ok1⟩ := decode h
      have ⟨mode, eq1⟩ := stateArg v1 hv1
      subst v1
      cases tail1 with
      | nil => cases ok1
      | cons v2 tail2 =>
        have ⟨hv2, ok2⟩ := decode ok1
        have ⟨busy, eq2⟩ := boolean v2 hv2
        subst v2
        cases tail2 with
        | nil => cases ok2
        | cons v3 tail3 =>
          have ⟨hv3, ok3⟩ := decode ok2
          have ⟨named, eq3⟩ := boolean v3 hv3
          subst v3
          cases tail3 with
          | nil => cases ok3
          | cons v4 tail4 =>
            have ⟨hv4, ok4⟩ := decode ok3
            have ⟨bucket, eq4⟩ := boolean v4 hv4
            subst v4
            cases tail4 with
            | nil => cases ok4
            | cons v5 tail5 =>
              have ⟨hv5, ok5⟩ := decode ok4
              have ⟨group, eq5⟩ := boolean v5 hv5
              subst v5
              cases tail5 with
              | cons _ _ => cases ok5
              | nil => exact (correct mem hm mode busy named bucket group).1.1

public theorem verify : Expected.claim := by
  refine ⟨rfl, rfl, rfl, rfl, rfl, rfl, ?_, ?_⟩
  · intro id body found
    cases id with
    | zero =>
      have same : Captured.body_0 = body := Option.some.inj found
      subst body
      exact ⟨found, rfl, fun args valid _ => safe args valid⟩
    | succ _ => cases found
  · exact ⟨stable, Captured.body_0, stateTy, decisionTy, Captured.body_0.locals.drop 6,
      rfl, rfl, rfl, rfl, rfl, rfl, correct⟩

end Proof
