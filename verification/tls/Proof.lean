module
prelude
public import Expected
import Anneal.MirWp
import Anneal.MirWp.V2ReturnMem

namespace Proof

open Spec

private def progress (s : Source) (r : Receiver) (h : List Gate) : Prop :=
  match r with
  | .waiting | .checking .commit => h = []
  | .checking .sourceExit => released s ∧ h = [.commit]
  | .checking .authorization => s = .gone ∧ h = [.sourceExit, .commit]
  | .installing | .serving => s = .gone ∧ h = complete
  | .refused => True

private theorem preserve {s t : Source} {r h} (before : progress s r h)
    (sent : released s → released t) (gone : s = .gone → t = .gone) :
    progress t r h := by
  cases r with
  | waiting => exact before
  | checking c =>
    cases c with
    | commit => exact before
    | sourceExit => exact ⟨sent before.1, before.2⟩
    | authorization => exact ⟨gone before.1, before.2⟩
  | refused => trivial
  | installing | serving => exact ⟨gone before.1, before.2⟩

private theorem held : false = true ↔ False := ⟨(by intro e; cases e), False.elim⟩
private theorem sent : true = true ↔ True := ⟨fun _ => True.intro, fun _ => rfl⟩

private theorem invariant {s b r h} (run : Trace s b r h) :
    s ≠ .invalid ∧ (b = true ↔ released s) ∧ progress s r h := by
  induction run with
  | start | cancel => exact ⟨(by intro e; cases e), held, rfl⟩
  | setup ok _ _ =>
    cases ok <;> exact ⟨(by intro e; cases e), held, rfl⟩
  | prepare ok _ _ _ =>
    cases ok with
    | false => exact ⟨(by intro e; cases e), held, True.intro⟩
    | true => exact ⟨(by intro e; cases e), held, rfl⟩
  | resolve commit _ ih =>
    cases commit with
    | false => exact ⟨(by intro e; cases e), held, preserve ih.2.2 (fun no => no) (by intro e; cases e)⟩
    | true => exact ⟨(by intro e; cases e), sent, preserve ih.2.2 (fun _ => True.intro) (by intro e; cases e)⟩
  | signal ok _ ih =>
    cases ok <;> exact ⟨(by intro e; cases e), sent, preserve ih.2.2 (fun _ => True.intro) (by intro e; cases e)⟩
  | exit _ ih => exact ⟨(by intro e; cases e), sent, preserve ih.2.2 (fun _ => True.intro) (fun _ => rfl)⟩
  | @fail s b c h _ ih =>
    cases c <;> exact ⟨ih.1, ih.2.1, True.intro⟩
  | @pass s b c h _ observed ih =>
    refine ⟨ih.1, ih.2.1, ?_⟩
    cases c with
    | commit => exact ⟨observed, congrArg (List.cons Gate.commit) ih.2.2⟩
    | sourceExit => exact ⟨observed, congrArg (List.cons Gate.sourceExit) ih.2.2.2⟩
    | authorization => exact ⟨ih.2.2.1, congrArg (List.cons Gate.authorization) ih.2.2.2⟩
  | installed _ ih => exact ih
  | failedInstall _ ih => exact ⟨ih.1, ih.2.1, True.intro⟩

private theorem ownership : Spec.ownership := by
  have ready : Trace .ready false .waiting [] := .setup true .start
  have staged : Trace .parked false (.checking .commit) [] := .prepare true ready (.inr rfl)
  have uncertain : Trace (.released false) true (.checking .commit) [] :=
    .signal false (.resolve true staged)
  refine ⟨?_, .cancel ready, .prepare false .start (.inl rfl), .resolve false staged, ?_, ?_⟩
  · intro s b r h run
    have ⟨valid, release, progress⟩ := invariant run
    refine ⟨valid, release, ?_, ?_, ?_⟩
    · intro yes resumed
      subst s
      exact release.mp yes
    · intro live
      subst r
      have gone : s = .gone := progress.1
      subst s
      exact ⟨rfl, release.mpr True.intro, progress.2⟩
    · intro both
      have ⟨resumed, live⟩ := both
      subst s
      subst r
      have impossible : Source.resumed = Source.gone := progress.1
      cases impossible
  · intro ok
    cases ok with
    | false => exact uncertain
    | true => exact .signal true (.resolve true staged)
  · -- A commit whose local result was uncertain can still reach the peer.
    have committed := Trace.pass uncertain True.intro
    have exited := Trace.pass (c := .sourceExit) (Trace.exit committed) rfl
    have allowed := Trace.pass (c := .authorization) exited True.intro
    exact Trace.installed allowed

open Trusted.MirAst Trusted.MirSemantics Anneal.MirWp

-- Read the compiler's two enum identities from the captured signature.
private def signature : Option (EnumTy × EnumTy) :=
  match Captured.body_0.locals with
  | .enum result :: .enum check :: .bool :: _ => some (check, result)
  | _ => none

private abbrev checkTy := (signature.get (by decide)).1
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
    (c : Spec.Check) (passed : Bool) :
    execProgV2 (entryProgForBody Captured.program 0) 32
      (Spec.request mem checkTy c passed)
      (fun result => result = Spec.reply mem decisionTy c passed) := by
  unfold execProgV2 initStateV2
  dsimp only [Spec.request]
  simp only [valid]
  cases c <;> cases passed <;> exact unchanged mem valid _ _

private theorem correct (mem : CallerMemory) (valid : validCallerMemory mem = true)
    (c : Spec.Check) (passed : Bool) :
    Spec.correct Captured.program mem checkTy decisionTy c passed := by
  have ⟨post, terminates, _, returned, eq⟩ :=
    wellFormed_and_spec_of_execV2 (entryProgForBody Captured.program 0)
      (Spec.request mem checkTy c passed) 32
      (fun result => result = Spec.reply mem decisionTy c passed)
      (execution mem valid c passed)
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

private theorem checkArg (v : Val) (h : checkValV2 v (.enum checkTy) = true) :
    ∃ c, v = .enumVal checkTy (Spec.tag c) := by
  cases v with
  | enumVal ty n =>
    have hv : checkVal (.enumVal ty n) (.enum checkTy) = true := h
    have ⟨⟨i, bound⟩, eq⟩ : ∃ idx : Fin 7, Val.enumVal ty n = .enumVal checkTy idx.val :=
      (checkVal_enum_iff.mp hv).2
    cases i with
    | zero => exact ⟨.commit, eq⟩
    | succ i =>
      have bound := Nat.lt_of_succ_lt_succ bound
      cases i with
      | zero => exact ⟨.sourceExit, eq⟩
      | succ i =>
        have bound := Nat.lt_of_succ_lt_succ bound
        cases i with
        | zero => exact ⟨.authorization, eq⟩
        | succ i =>
          have bound := Nat.lt_of_succ_lt_succ bound
          cases i with
          | zero => exact ⟨.preflight, eq⟩
          | succ i =>
            have bound := Nat.lt_of_succ_lt_succ bound
            cases i with
            | zero => exact ⟨.stage, eq⟩
            | succ i =>
              have bound := Nat.lt_of_succ_lt_succ bound
              cases i with
              | zero => exact ⟨.resolve, eq⟩
              | succ i =>
                have bound := Nat.lt_of_succ_lt_succ bound
                cases i with
                | zero => exact ⟨.signal, eq⟩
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
    have h : checkArgsMatchV2 args [.enum checkTy, .bool] = true := valid.2.1
    cases args with
    | nil => cases h
    | cons v vs =>
      have ⟨hv, hvs⟩ := decode h
      have ⟨c, eq⟩ := checkArg v hv
      subst v
      cases vs with
      | nil => cases hvs
      | cons w ws =>
        have ⟨hw, hws⟩ := decode hvs
        have ⟨passed, eq⟩ := boolean w hw
        subst w
        cases ws with
        | cons _ _ => cases hws
        | nil => exact (correct mem hm c passed).1.1

public theorem verify : Expected.claim := by
  refine ⟨rfl, rfl, rfl, rfl, rfl, rfl, ?_, ?_⟩
  · intro id body found
    cases id with
    | zero =>
      have same : Captured.body_0 = body := Option.some.inj found
      subst body
      exact ⟨found, rfl, fun args valid _ => safe args valid⟩
    | succ _ => cases found
  · exact ⟨ownership, Captured.body_0, checkTy, decisionTy, Captured.body_0.locals.drop 3,
      rfl, rfl, rfl, rfl, rfl, rfl, correct⟩

end Proof
