module
prelude
public import Trusted.MirSemantics

@[expose] public section

namespace Spec

open Trusted.MirAst Trusted.MirSemantics

-- Owner ordinals are Source, Unconfirmed, Successor. The five results are
-- WrongOperation, RefuseSource, RollBack, Wait and Promote, respectively.
-- Operation equality and the current phase are provided by the controller.
def required (same pending : Bool) (report : Fin 3) : Nat :=
  match same, report.val, pending with
  | false, _, _ => 0
  | true, 0, true => 1
  | true, 0, false => 2
  | true, 1, _ => 3
  | true, _, _ => 4

-- Each report describes one proposed transfer. Keep its operation in the
-- phase, so a reply for a different ID or profile cannot finish this one.
structure Ticket where
  id : Nat
  profile : Nat

def sameTicket (expected offered : Ticket) : Bool :=
  (offered.id == expected.id) && (offered.profile == expected.profile)

inductive Phase where
  | pending (op : Ticket)
  | uncertain (op : Ticket)
  | active (op : Ticket)
  | resumed
  | fenced

def fence : Phase → Phase
  | .pending op | .uncertain op => .uncertain op
  | .active op => .active op
  | _ => .fenced

def applyDecision (op : Ticket) (before : Phase) : Nat → Phase
  | 2 => .resumed
  | 3 => .uncertain op
  | 4 => .active op
  | _ => before

def reconcile (p : Phase) (offered : Ticket) (report : Fin 3) : Phase :=
  match p with
  | .pending op => applyDecision op p (required (sameTicket op offered) false report)
  | .uncertain op => applyDecision op p (required (sameTicket op offered) true report)
  | _ => p

-- Any finite sequence of authoritative reports and fences after uncertainty.
inductive After (op : Ticket) : Phase → Prop where
  | start : After op (.uncertain op)
  | revoke {p} : After op p → After op (fence p)
  | report {p} (offered : Ticket) (owner : Fin 3) :
      After op p → After op (reconcile p offered owner)

def reconciliation : Prop :=
  (∀ op offered owner, offered ≠ op →
    reconcile (.pending op) offered owner = .pending op ∧
    reconcile (.uncertain op) offered owner = .uncertain op) ∧
  (∀ op p, After op p → p = .uncertain op ∨ p = .active op) ∧
  (∀ op offered owner,
    reconcile (.uncertain op) offered owner = .active op ↔ offered = op ∧ owner.val = 2) ∧
  (∀ op, fence (.pending op) = .uncertain op ∧
    reconcile (.pending op) op ⟨0, by decide⟩ = .resumed ∧
    reconcile (.pending op) op ⟨1, by decide⟩ = .uncertain op ∧
    reconcile (.pending op) op ⟨2, by decide⟩ = .active op) ∧
  (∀ offered owner, reconcile .fenced offered owner = .fenced)

def request (mem : CallerMemory) (owner : EnumTy) (same pending : Bool) (report : Fin 3) : Query :=
  { callerMem := mem, args := [.bool same, .bool pending, .enumVal owner report.val] }

def reply (mem : CallerMemory) (decision : EnumTy) (same pending : Bool) (report : Fin 3) : TerminalOut :=
  .returned ⟨.enumVal decision (required same pending report), mem⟩

-- Require a terminating execution and the specified result on every path.
noncomputable def correct (p : Program) (mem : CallerMemory) (owner decision : EnumTy)
    (same pending : Bool) (report : Fin 3) : Prop :=
  let entry := entryProgForBody p 0
  let q := request mem owner same pending report
  let out := reply mem decision same pending report
  SatisfiesPostV2 entry q (fun result => result = out) ∧
    (¬ DivergesV2 entry q) ∧ BehaviorV2 entry q out

noncomputable def specs : SpecsV2 :=
  { safety := fun _ _ => True
    property := fun p =>
      reconciliation ∧
      ∃ body owner decision tail,
        p.bodies = [body] ∧ body.identity = "rust-path-v1::confirmation::decide" ∧
        body.argumentCount = 3 ∧
        body.locals = .enum decision :: .bool :: .bool :: .enum owner :: tail ∧
        owner.discriminants = [0, 1, 2] ∧ decision.discriminants = [0, 1, 2, 3, 4] ∧
        ∀ mem, validCallerMemory mem = true →
          ∀ same pending report, correct p mem owner decision same pending report }

end Spec

end
