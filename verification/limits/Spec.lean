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

-- Check all three byte counts independently. A small total cannot make
-- room for an over-limit lane. No addition is needed for the decision.
def required (fragment plain output maxFragment maxPlain maxOutput : Word) : Bool :=
  (decide (number fragment ≤ number maxFragment) &&
    decide (number plain ≤ number maxPlain)) &&
    decide (number output ≤ number maxOutput)

def withinLimits : Prop :=
  (∀ a b c x y z, required a b c x y z = true ↔
    (a.bits.toNat ≤ x.bits.toNat ∧ b.bits.toNat ≤ y.bits.toNat) ∧
      c.bits.toNat ≤ z.bits.toNat) ∧
  (∀ a b c, required a b c a b c = true)

def request (a b c x y z : Word) : Query :=
  { args := [a.val, b.val, c.val, x.val, y.val, z.val] }

def reply (a b c x y z : Word) : TerminalOut :=
  .returned ⟨.bool (required a b c x y z), ⟨[]⟩⟩

noncomputable def correct (p : Program) (body : Body) (a b c x y z : Word) : Prop :=
  let entry := entryProgForBody p 0
  let q := request a b c x y z
  let out := reply a b c x y z
  ValidEntryArgs body q.args ∧ SatisfiesPost entry q (fun result => result = out) ∧
    (¬ Diverges entry q) ∧ Behavior entry q out

noncomputable def specs : Specs :=
  { safety := fun _ _ => True
    property := fun p =>
      withinLimits ∧
      ∃ body tail,
        p.bodies = [body] ∧ body.identity = "rust-path-v1::limits::fits" ∧
        body.argumentCount = 6 ∧
        body.locals = .bool :: .int .i64 false :: .int .i64 false :: .int .i64 false ::
          .int .i64 false :: .int .i64 false :: .int .i64 false :: tail ∧
          ∀ a b c x y z, correct p body a b c x y z }

end Spec

end
