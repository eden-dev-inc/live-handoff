module
prelude
public import Expected
import Anneal.MirWp
import Anneal.MirWp.V2ReturnMem

namespace Proof

open Trusted.MirAst Trusted.MirSemantics Anneal.MirWp

private theorem matchSelf (op : Spec.Ticket) : Spec.sameTicket op op = true := by
  change (Nat.beq op.id op.id && Nat.beq op.profile op.profile) = true
  rw [Nat.beq_refl, Nat.beq_refl]
  rfl

private theorem ticketEq {op offered : Spec.Ticket} (h : Spec.sameTicket op offered = true) :
    offered = op := by
  cases op with
  | mk id profile =>
    cases offered with
    | mk other next =>
      change (Nat.beq other id && Nat.beq next profile) = true at h
      cases g : Nat.beq other id with
      | false => rw [g] at h; cases h
      | true =>
        rw [g] at h
        have a := Nat.eq_of_beq_eq_true g
        have b := Nat.eq_of_beq_eq_true (show Nat.beq next profile = true from h)
        subst other
        subst next
        rfl

private theorem mismatch {op offered : Spec.Ticket} (diff : offered ≠ op) :
    Spec.sameTicket op offered = false := by
  cases h : Spec.sameTicket op offered with
  | false => rfl
  | true => exact False.elim (diff (ticketEq h))

private theorem stale (op offered : Spec.Ticket) (owner : Fin 3) (diff : offered ≠ op) :
    Spec.reconcile (.pending op) offered owner = .pending op ∧
    Spec.reconcile (.uncertain op) offered owner = .uncertain op := by
  simp only [Spec.reconcile, mismatch diff]
  exact ⟨rfl, rfl⟩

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

private theorem staysClosed {op p} (run : Spec.After op p) :
    p = .uncertain op ∨ p = .active op := by
  induction run with
  | start => exact .inl rfl
  | revoke _ ih =>
    cases ih with
    | inl eq => rw [eq]; exact .inl rfl
    | inr eq => rw [eq]; exact .inr rfl
  | @report p offered owner _ ih =>
    cases ih with
    | inr eq => rw [eq]; exact .inr rfl
    | inl eq =>
      subst p
      cases h : Spec.sameTicket op offered with
      | false =>
        simp only [Spec.reconcile, h]
        exact .inl rfl
      | true =>
        simp only [Spec.reconcile, h]
        revert owner
        apply reports
        · exact .inl rfl
        · exact .inl rfl
        · exact .inr rfl

private theorem resolution (op offered : Spec.Ticket) (owner : Fin 3) :
    Spec.reconcile (.uncertain op) offered owner = .active op ↔
      offered = op ∧ owner.val = 2 := by
  cases h : Spec.sameTicket op offered with
  | false =>
    simp only [Spec.reconcile, h]
    constructor
    · intro e
      cases e
    · intro ok
      rw [ok.1, matchSelf] at h
      cases h
  | true =>
    have same := ticketEq h
    subst offered
    simp only [Spec.reconcile, matchSelf]
    revert owner
    apply reports
    · constructor
      · intro e; cases e
      · intro ok; cases ok.2
    · constructor
      · intro e; cases e
      · intro ok; cases ok.2
    · exact ⟨fun _ => ⟨True.intro, rfl⟩, fun _ => rfl⟩

private theorem reconciliation : Spec.reconciliation := by
  refine ⟨stale, fun _ _ run => staysClosed run, resolution, ?_, fun _ _ => rfl⟩
  intro op
  simp only [Spec.reconcile, matchSelf]
  exact ⟨rfl, rfl, rfl, rfl⟩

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
    (same pending : Bool) (report : Fin 3) :
    execProgV2 (entryProgForBody Captured.program 0) 32
      (Spec.request mem ownerTy same pending report)
      (fun result => result = Spec.reply mem decisionTy same pending report) := by
  unfold execProgV2 initStateV2
  dsimp only [Spec.request]
  simp only [valid]
  cases report with
  | mk n bound =>
    cases n with
    | zero => cases same <;> cases pending <;> exact unchanged mem valid _ _
    | succ n =>
      cases n with
      | zero => cases same <;> cases pending <;> exact unchanged mem valid _ _
      | succ n =>
        cases n with
        | zero => cases same <;> cases pending <;> exact unchanged mem valid _ _
        | succ n =>
          exact False.elim (Nat.not_lt_zero n (Nat.lt_of_succ_lt_succ
            (Nat.lt_of_succ_lt_succ (Nat.lt_of_succ_lt_succ bound))))

private theorem correct (mem : CallerMemory) (valid : validCallerMemory mem = true)
    (same pending : Bool) (report : Fin 3) :
    Spec.correct Captured.program mem ownerTy decisionTy same pending report := by
  have ⟨post, terminates, _, returned, eq⟩ :=
    wellFormed_and_spec_of_execV2 (entryProgForBody Captured.program 0)
      (Spec.request mem ownerTy same pending report) 32
      (fun result => result = Spec.reply mem decisionTy same pending report)
      (execution mem valid same pending report)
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
        have ⟨pending, eq⟩ := boolean w hw
        subst w
        cases ws with
        | nil => cases hws
        | cons x xs =>
          have ⟨hx, hxs⟩ := decode hws
          have ⟨report, eq⟩ := owner x hx
          subst x
          cases xs with
          | cons _ _ => cases hxs
          | nil => exact (correct mem hm same pending report).1.1

public theorem verify : Expected.claim := by
  refine ⟨rfl, rfl, rfl, rfl, rfl, rfl, ?_, ?_⟩
  · intro id body found
    cases id with
    | zero =>
      have same : Captured.body_0 = body := Option.some.inj found
      subst body
      exact ⟨found, rfl, fun args valid _ => safe args valid⟩
    | succ _ => cases found
  · exact ⟨reconciliation, Captured.body_0, ownerTy, decisionTy, Captured.body_0.locals.drop 4,
      rfl, rfl, rfl, rfl, rfl, rfl, correct⟩

end Proof
