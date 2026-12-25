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
      ∃ body owner decision tail,
        p.bodies = [body] ∧ body.identity = "rust-path-v1::confirmation::decide" ∧
        body.argumentCount = 3 ∧
        body.locals = .enum decision :: .bool :: .bool :: .enum owner :: tail ∧
        owner.discriminants = [0, 1, 2] ∧ decision.discriminants = [0, 1, 2, 3, 4] ∧
        ∀ mem, validCallerMemory mem = true →
          ∀ same pending report, correct p mem owner decision same pending report }

end Spec

end
