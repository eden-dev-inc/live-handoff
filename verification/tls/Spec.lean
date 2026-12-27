module
prelude
public import Trusted.MirSemantics

@[expose] public section

namespace Spec

-- These are the inputs and output discriminants of activation::decide.
-- Resolve takes the caller's commit intent. Other checks report an effect.
inductive Check where
  | commit | sourceExit | authorization | preflight | stage | resolve | signal

def tag : Check → Nat
  | .commit => 0
  | .sourceExit => 1
  | .authorization => 2
  | .preflight => 3
  | .stage => 4
  | .resolve => 5
  | .signal => 6

def required (check : Check) (passed : Bool) : Nat :=
  match check with
  | .commit => if passed then 1 else 0
  | .sourceExit => if passed then 2 else 0
  | .authorization => if passed then 3 else 0
  | .preflight => if passed then 5 else 4
  | .stage => if passed then 6 else 7
  | .resolve => if passed then 8 else 7
  | .signal => if passed then 10 else 9

inductive Gate where
  | commit | sourceExit | authorization

def Gate.check : Gate → Check
  | .commit => .commit
  | .sourceExit => .sourceExit
  | .authorization => .authorization

inductive Receiver where
  | waiting
  | checking (gate : Gate)
  | refused
  | installing
  | serving

def dispatch : Nat → Receiver
  | 1 => .checking .sourceExit
  | 2 => .checking .authorization
  | 3 => .installing
  | _ => .refused

-- The original endpoint is live throughout preflight. A staged endpoint
-- belongs to the prepared handle. Only a signal outcome can follow release.
inductive Source where
  | live | ready | kept | parked | resumed | relinquished
  | released (sendSucceeded : Bool)
  | gone | invalid

def sourceAction : Nat → Source
  | 4 => .kept
  | 5 => .ready
  | 6 => .parked
  | 7 => .resumed
  | 8 => .relinquished
  | 9 => .released false
  | 10 => .released true
  | _ => .invalid

def released : Source → Prop
  | .relinquished | .released _ | .gone => True
  | _ => False

-- A signal may arrive while the sender is in the call or despite a local
-- error. The channel and pidfd must identify the same grant and worker.
def possible (s : Source) : Gate → Prop
  | .commit => released s
  | .sourceExit => s = .gone
  | .authorization => True

-- A single grant, with one-call or split preparation. The flag records the
-- irrevocable decision independently of the actions returned by the source.
inductive Trace : Source → Bool → Receiver → List Gate → Prop where
  | start : Trace .live false .waiting []
  | setup (ok : Bool) : Trace .live false .waiting [] →
      Trace (sourceAction (required .preflight ok)) false .waiting []
  | cancel : Trace .ready false .waiting [] → Trace .kept false .waiting []
  | prepare {s} (ok : Bool) : Trace s false .waiting [] → (s = .live ∨ s = .ready) →
      Trace (sourceAction (required .stage ok)) false (if ok then .checking .commit else .refused) []
  | resolve {r h} (commit : Bool) : Trace .parked false r h →
      Trace (sourceAction (required .resolve commit)) commit r h
  | signal {r h} (ok : Bool) : Trace .relinquished true r h →
      Trace (sourceAction (required .signal ok)) true r h
  | exit {s r h} : Trace s true r h → Trace .gone true r h
  | fail {s b c h} : Trace s b (.checking c) h →
      Trace s b (dispatch (required c.check false)) h
  | pass {s b c h} : Trace s b (.checking c) h → possible s c →
      Trace s b (dispatch (required c.check true)) (c :: h)
  | installed {s b h} : Trace s b .installing h → Trace s b .serving h
  | failedInstall {s b h} : Trace s b .installing h → Trace s b .refused h

def complete : List Gate := [.authorization, .sourceExit, .commit]

-- Progress witnesses rule out vacuous safety by refusing all handoffs.
def ownership : Prop :=
  (∀ s attempted r h, Trace s attempted r h →
    s ≠ .invalid ∧
    (attempted = true ↔ released s) ∧
    (attempted = true → s ≠ .resumed) ∧
    (r = .serving → s = .gone ∧ attempted = true ∧ h = complete) ∧
    ¬ (s = .resumed ∧ r = .serving)) ∧
  Trace .kept false .waiting [] ∧
  Trace .resumed false .refused [] ∧
  Trace .resumed false (.checking .commit) [] ∧
  (∀ ok, Trace (.released ok) true (.checking .commit) []) ∧
  Trace .gone true .serving complete

open Trusted.MirAst Trusted.MirSemantics

def request (mem : CallerMemory) (step : EnumTy) (c : Check) (passed : Bool) : Query :=
  { callerMem := mem, args := [.enumVal step (tag c), .bool passed] }

def reply (mem : CallerMemory) (decision : EnumTy) (c : Check) (passed : Bool) : TerminalOut :=
  .returned ⟨.enumVal decision (required c passed), mem⟩

-- Every call terminates with the specified action and unchanged caller memory.
noncomputable def correct (p : Program) (mem : CallerMemory) (step decision : EnumTy)
    (c : Check) (passed : Bool) : Prop :=
  let entry := entryProgForBody p 0
  let q := request mem step c passed
  let out := reply mem decision c passed
  SatisfiesPostV2 entry q (fun result => result = out) ∧
    (¬ DivergesV2 entry q) ∧ BehaviorV2 entry q out

noncomputable def specs : SpecsV2 :=
  { safety := fun _ _ => True
    property := fun p =>
      ownership ∧
      ∃ body step decision tail,
        p.bodies = [body] ∧ body.identity = "rust-path-v1::activation::decide" ∧
        body.argumentCount = 2 ∧
        body.locals = .enum decision :: .enum step :: .bool :: tail ∧
        step.discriminants = [0, 1, 2, 3, 4, 5, 6] ∧
        decision.discriminants = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10] ∧
        ∀ mem, validCallerMemory mem = true →
          ∀ c passed, correct p mem step decision c passed }

end Spec

end
