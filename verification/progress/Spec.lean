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

inductive Kind where
  | application | request | reply | unsupported

def tag : Kind → Nat
  | .application => 0
  | .request => 1
  | .reply => 2
  | .unsupported => 3

-- A request can be partway through a short write. A deferred reply still
-- needs a full record. Neither can have later output in the new generation.
def required (kind : Kind) (pending write record : Word) : Bool :=
  match kind with
  | .application => (number pending == 0) || (number write != 0)
  | .request => (number pending != 0) && (number write == 0)
  | .reply => decide (number pending ≥ number record) && (number write == 0)
  | .unsupported => false

def progress : Prop :=
  ∀ pending write record,
    (required .application pending write record = true ↔
      pending.bits.toNat = 0 ∨ write.bits.toNat ≠ 0) ∧
    (required .request pending write record = true ↔
      pending.bits.toNat ≠ 0 ∧ write.bits.toNat = 0) ∧
    (required .reply pending write record = true ↔
      record.bits.toNat ≤ pending.bits.toNat ∧ write.bits.toNat = 0) ∧
    required .unsupported pending write record = false

def request (output : EnumTy) (kind : Kind) (a b c : Word) : Query :=
  { args := [.enumVal output (tag kind), a.val, b.val, c.val] }

def reply (kind : Kind) (a b c : Word) : TerminalOut :=
  .returned ⟨.bool (required kind a b c), ⟨[]⟩⟩

noncomputable def correct (p : Program) (body : Body) (output : EnumTy)
    (kind : Kind) (a b c : Word) : Prop :=
  let entry := entryProgForBody p 0
  let q := request output kind a b c
  let out := reply kind a b c
  ValidEntryArgs body q.args ∧ SatisfiesPost entry q (fun result => result = out) ∧
    (¬ Diverges entry q) ∧ Behavior entry q out

noncomputable def specs : Specs :=
  { safety := fun _ _ => True
    property := fun p =>
      progress ∧
      ∃ body output tail,
        p.bodies = [body] ∧ body.identity = "rust-path-v1::progress::valid" ∧
        body.argumentCount = 4 ∧
        body.locals = .bool :: .enum output :: .int .i64 false :: .int .i64 false ::
          .int .i64 false :: tail ∧
        output.discriminants = [0, 1, 2, 3] ∧
          ∀ kind a b c, correct p body output kind a b c }

end Spec

end
