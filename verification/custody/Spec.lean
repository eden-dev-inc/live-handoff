module
prelude
public import Trusted.MirSemantics

@[expose] public section

namespace Spec

open Trusted.MirAst Trusted.MirSemantics

-- Reports are Source, Unconfirmed and Successor. A sealed route can
-- point to exactly one process or stay closed. Only a matching report
-- from the correct side of the irreversible release may open it.
def required (same released : Bool) (report : Fin 3) : Nat :=
  match same, released, report.val with
  | true, false, 0 => 1
  | true, true, 2 => 2
  | _, _, _ => 0

-- A ticket binds the slot, operation, profile and process pair. The
-- controller supplies the equality test and authenticates reports.
-- Once confirmed, the slot is terminal for this ticket.
def step (route : Nat) (same : Bool) (report : Fin 3) : Nat :=
  if route == 0 then required same true report else route

inductive AfterRelease : Nat → Prop where
  | sealed : AfterRelease 0
  | observe {route} : AfterRelease route → (same : Bool) → (report : Fin 3) →
      AfterRelease (step route same report)

def publish (pool : Nat → Nat) (slot next : Nat) : Nat → Nat :=
  fun client => if client == slot then next else pool client

def isolation : Prop :=
  (∀ route, AfterRelease route → route = 0 ∨ route = 2) ∧
  (∀ same report, step 0 same report = 2 ↔ same = true ∧ report.val = 2) ∧
  (∀ released report, required false released report = 0) ∧
  (∀ same released, required same released ⟨1, by decide⟩ = 0) ∧
  (∀ report, required true false report = 1 ↔ report.val = 0) ∧
  (∀ pool slot next other, other ≠ slot → publish pool slot next other = pool other)

def request (mem : CallerMemory) (owner : EnumTy) (same released : Bool) (report : Fin 3) : Query :=
  { callerMem := mem, args := [.bool same, .bool released, .enumVal owner report.val] }

def reply (mem : CallerMemory) (decision : EnumTy) (same released : Bool) (report : Fin 3) : TerminalOut :=
  .returned ⟨.enumVal decision (required same released report), mem⟩

-- Require a terminating execution and the specified result on every path.
noncomputable def correct (p : Program) (mem : CallerMemory) (owner decision : EnumTy)
    (same released : Bool) (report : Fin 3) : Prop :=
  let entry := entryProgForBody p 0
  let q := request mem owner same released report
  let out := reply mem decision same released report
  SatisfiesPostV2 entry q (fun result => result = out) ∧
    (¬ DivergesV2 entry q) ∧ BehaviorV2 entry q out

noncomputable def specs : SpecsV2 :=
  { safety := fun _ _ => True
    property := fun p =>
      isolation ∧
      ∃ body owner decision tail,
        p.bodies = [body] ∧ body.identity = "rust-path-v1::custody::decide" ∧
        body.argumentCount = 3 ∧
        body.locals = .enum decision :: .bool :: .bool :: .enum owner :: tail ∧
        owner.discriminants = [0, 1, 2] ∧ decision.discriminants = [0, 1, 2] ∧
        ∀ mem, validCallerMemory mem = true →
          ∀ same released report, correct p mem owner decision same released report }

end Spec

end
