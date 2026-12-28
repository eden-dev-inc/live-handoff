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

-- A fresh attempt cannot reuse a reserved transfer ID or reinstall an old release.
def required (previous offered serving release : Word) : Bool :=
  decide (number previous < number offered) && decide (number serving < number release)

def fresh : Prop :=
  ∀ i n a k, required i n a k = true ↔
    i.bits.toNat.succ ≤ n.bits.toNat ∧ a.bits.toNat.succ ≤ k.bits.toNat

def request (i n a k : Word) : Query :=
  { args := [i.val, n.val, a.val, k.val] }

def reply (i n a k : Word) : TerminalOut :=
  .returned ⟨.bool (required i n a k), ⟨[]⟩⟩

noncomputable def correct (p : Program) (body : Body) (i n a k : Word) : Prop :=
  let entry := entryProgForBody p 0
  let q := request i n a k
  let out := reply i n a k
  ValidEntryArgs body q.args ∧ SatisfiesPost entry q (fun result => result = out) ∧
    (¬ Diverges entry q) ∧ Behavior entry q out

noncomputable def specs : Specs :=
  { safety := fun _ _ => True
    property := fun p =>
      fresh ∧
      ∃ body tail,
        p.bodies = [body] ∧ body.identity = "rust-path-v1::admission::allows" ∧
        body.argumentCount = 4 ∧
        body.locals = .bool :: .int .i64 false :: .int .i64 false :: .int .i64 false ::
          .int .i64 false :: tail ∧
          ∀ i n a k, correct p body i n a k }

end Spec

end
