module
prelude
public import Expected
import Anneal.MirWp
import Anneal.MirWp.V2ReturnMem

namespace Proof

open Trusted.MirAst Trusted.MirSemantics Anneal.MirWp

private theorem reports (P : Fin 3 → Prop)
    (a : P ⟨0, by decide⟩) (b : P ⟨1, by decide⟩) (c : P ⟨2, by decide⟩) :
    ∀ i, P i := by
  intro i
  cases i with
  | mk k bound =>
    cases k with
    | zero => exact a
    | succ k =>
      cases k with
      | zero => exact b
      | succ k =>
        cases k with
        | zero => exact c
        | succ k => exact False.elim (Nat.not_lt_zero k
            (Nat.lt_of_succ_lt_succ (Nat.lt_of_succ_lt_succ (Nat.lt_of_succ_lt_succ bound))))

private theorem neverSource {route} (run : Spec.AfterRelease route) :
    route = 0 ∨ route = 2 := by
  induction run with
  | sealed => exact .inl rfl
  | @observe route _ same report ih =>
    cases ih with
    | inr eq => rw [eq]; exact .inr rfl
    | inl eq =>
      rw [eq]
      cases same with
      | false => exact .inl rfl
      | true =>
        revert report
        apply reports
        · exact .inl rfl
        · exact .inl rfl
        · exact .inr rfl

private theorem isolation : Spec.isolation := by
  refine ⟨fun _ run => neverSource run, ?_, ?_, ?_, ?_, ?_⟩
  · intro same
    cases same with
    | false =>
      intro report
      constructor
      · intro h; cases h
      · intro h; cases h.1
    | true =>
      apply reports
      · constructor
        · intro h; cases h
        · intro h; cases h.2
      · constructor
        · intro h; cases h
        · intro h; cases h.2
      · exact ⟨fun _ => ⟨rfl, rfl⟩, fun _ => rfl⟩
  · intro released report; rfl
  · intro same released; cases same <;> cases released <;> rfl
  · apply reports
    · exact ⟨fun _ => rfl, fun _ => rfl⟩
    · constructor <;> intro h <;> cases h
    · constructor <;> intro h <;> cases h
  · intro pool slot next other diff
    unfold Spec.publish
    cases h : other == slot with
    | false => rfl
    | true => exact False.elim (diff (Nat.eq_of_beq_eq_true h))

-- Read the compiler's two enum identities from the captured signature.
private def signature : Option (EnumTy × EnumTy) :=
  match Captured.body_0.locals with
  | .enum result :: .bool :: .bool :: .enum owner :: _ => some (owner, result)
  | _ => none

private abbrev ownerTy := (signature.get (by decide)).1
private abbrev decisionTy := (signature.get (by decide)).2

-- The transfer decision cannot alter caller memory. Profile v2 carries
-- it through execution even though the arguments are all values.
private theorem unchanged (mem : CallerMemory) (valid : validCallerMemory mem = true)
    (tag : Nat) (locals : List LocalSlot) :
    TerminalOut.returned ⟨.enumVal decisionTy tag,
      extractReturnMemoryV2 mem (entryMemoryWithCaller mem) locals⟩ =
        .returned ⟨.enumVal decisionTy tag, mem⟩ := by
  rw [extractReturnMemoryV2_entry_eq locals valid]

-- The step bound belongs to the execution certificate. The specification
-- requires termination, without imposing a bound on the semantics.
private theorem execution (mem : CallerMemory) (valid : validCallerMemory mem = true)
    (same released : Bool) (report : Fin 3) :
    execProgV2 (entryProgForBody Captured.program 0) 32
      (Spec.request mem ownerTy same released report)
      (fun result => result = Spec.reply mem decisionTy same released report) := by
  unfold execProgV2 initStateV2
  dsimp only [Spec.request]
  simp only [valid]
  cases report with
  | mk n bound =>
    cases n with
    | zero => cases same <;> cases released <;> exact unchanged mem valid _ _
    | succ n =>
      cases n with
      | zero => cases same <;> cases released <;> exact unchanged mem valid _ _
      | succ n =>
        cases n with
        | zero => cases same <;> cases released <;> exact unchanged mem valid _ _
        | succ n =>
          exact False.elim (Nat.not_lt_zero n (Nat.lt_of_succ_lt_succ
            (Nat.lt_of_succ_lt_succ (Nat.lt_of_succ_lt_succ bound))))

private theorem correct (mem : CallerMemory) (valid : validCallerMemory mem = true)
    (same released : Bool) (report : Fin 3) :
    Spec.correct Captured.program mem ownerTy decisionTy same released report := by
  have ⟨post, terminates, _, returned, eq⟩ :=
    wellFormed_and_spec_of_execV2 (entryProgForBody Captured.program 0)
      (Spec.request mem ownerTy same released report) 32
      (fun result => result = Spec.reply mem decisionTy same released report)
      (execution mem valid same released report)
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

private theorem owner (v : Val) (h : checkValV2 v (.enum ownerTy) = true) :
    ∃ idx : Fin 3, v = .enumVal ownerTy idx.val := by
  cases v with
  | enumVal ty tag =>
    have hv : checkVal (.enumVal ty tag) (.enum ownerTy) = true := h
    exact (checkVal_enum_iff.mp hv).2
  | boxPtr _ len => cases len <;> cases h
  | optionVal value => cases value <;> cases h
  | _ => cases h

private theorem safe (q : Query) (valid : ValidEntryArgsV2 Captured.body_0 q) :
    WellFormedV2 (entryProgForBody Captured.program 0) q := by
  cases q with
  | mk args mem =>
    have hm : validCallerMemory mem = true := valid.1
    have h : checkArgsMatchV2 args [.bool, .bool, .enum ownerTy] = true := valid.2.1
    cases args with
    | nil => cases h
    | cons v vs =>
      have ⟨hv, hvs⟩ := decode h
      have ⟨same, eq⟩ := boolean v hv
      subst v
      cases vs with
      | nil => cases hvs
      | cons w ws =>
        have ⟨hw, hws⟩ := decode hvs
        have ⟨released, eq⟩ := boolean w hw
        subst w
        cases ws with
        | nil => cases hws
        | cons x xs =>
          have ⟨hx, hxs⟩ := decode hws
          have ⟨report, eq⟩ := owner x hx
          subst x
          cases xs with
          | cons _ _ => cases hxs
          | nil => exact (correct mem hm same released report).1.1

public theorem verify : Expected.claim := by
  refine ⟨rfl, rfl, rfl, rfl, rfl, rfl, ?_, ?_⟩
  · intro id body found
    cases id with
    | zero =>
      have same : Captured.body_0 = body := Option.some.inj found
      subst body
      exact ⟨found, rfl, fun args valid _ => safe args valid⟩
    | succ _ => cases found
  · exact ⟨isolation, Captured.body_0, ownerTy, decisionTy, Captured.body_0.locals.drop 4,
      rfl, rfl, rfl, rfl, rfl, rfl, correct⟩

end Proof
