module
prelude
public import Trusted.MirSemantics

@[expose] public section

namespace Spec

open Trusted.MirAst Trusted.MirSemantics

-- MIR stores integer payloads in 128 bits. Quantify over every canonical u64.
structure Word where
  bits : BitVec 128
  valid : truncateBits .i64 bits = bits

def Word.val (w : Word) : Val := .scalar ⟨.i64, false, w.bits⟩

def number (w : Word) : Int := Int.ofNat w.bits.toNat

-- Exact is for confirmation, Newer is for entering a fresh transfer.
def required (newer : Bool) (base profile offered proposed : Word) : Bool :=
  let id := if newer then decide (number offered > number base)
            else number offered == number base
  id && (number proposed == number profile)

def request (rule : EnumTy) (newer : Bool)
    (base profile offered proposed : Word) : Query :=
  { args := [.enumVal rule (if newer then 1 else 0), base.val, profile.val,
      offered.val, proposed.val] }

def reply (newer : Bool) (base profile offered proposed : Word) :
    TerminalOut :=
  .returned ⟨.bool (required newer base profile offered proposed), ⟨[]⟩⟩

noncomputable def correct (p : Program) (body : Body) (rule : EnumTy)
    (newer : Bool) (base profile offered proposed : Word) : Prop :=
  let entry := entryProgForBody p 0
  let q := request rule newer base profile offered proposed
  let out := reply newer base profile offered proposed
  ValidEntryArgs body q.args ∧ SatisfiesPost entry q (fun result => result = out) ∧
    (¬ Diverges entry q) ∧ Behavior entry q out

noncomputable def specs : Specs :=
  { safety := fun _ _ => True
    property := fun p =>
      ∃ body rule tail,
        p.bodies = [body] ∧ body.identity = "rust-path-v1::identity::decide" ∧
        body.argumentCount = 5 ∧
        body.locals = .bool :: .enum rule :: .int .i64 false :: .int .i64 false ::
          .int .i64 false :: .int .i64 false :: tail ∧
        rule.discriminants = [0, 1] ∧
          ∀ newer base profile offered proposed,
            correct p body rule newer base profile offered proposed }

end Spec

end
