module
prelude
public import Trusted.MirSemantics

@[expose] public section

namespace Spec

-- The variant tags below follow activation.rs. A successful check advances
-- by one step. Authorization only permits installation of the pending state.
inductive Check where
  | commit
  | sourceExit
  | authorization

def tag : Check → Nat
  | .commit => 0
  | .sourceExit => 1
  | .authorization => 2

def required (check : Check) (passed : Bool) : Nat :=
  if passed then tag check + 1 else 0

inductive Receiver where
  | checking (check : Check)
  | refused
  | installing
  | serving

def dispatch : Nat → Receiver
  | 1 => .checking .sourceExit
  | 2 => .checking .authorization
  | 3 => .installing
  | _ => .refused

-- A local send error is ambiguous. In either case the source gave up its
-- owner before attempting to signal commit. A valid signal can still arrive.
inductive Source where
  | parked
  | resumed
  | released (sendSucceeded : Bool)
  | gone

def released : Source → Prop
  | .released _ | .gone => True
  | _ => False

-- The channel and pidfd must report truthful observations about the same
-- operation. Policy approval is an external input and can fail at any time.
def possible (s : Source) : Check → Prop
  | .commit => released s
  | .sourceExit => s = .gone
  | .authorization => True

-- One grant, two workers. The history records successful receiver checks,
-- newest first. Source exit may precede the successor reading the signal.
inductive Trace : Source → Bool → Receiver → List Check → Prop where
  | staged : Trace .parked false (.checking .commit) []
  | rollback {r h} : Trace .parked false r h → Trace .resumed false r h
  | attempt {r h} (ok : Bool) : Trace .parked false r h → Trace (.released ok) true r h
  | exit {ok r h} : Trace (.released ok) true r h → Trace .gone true r h
  | fail {s b c h} : Trace s b (.checking c) h → Trace s b (dispatch (required c false)) h
  | pass {s b c h} : Trace s b (.checking c) h → possible s c →
      Trace s b (dispatch (required c true)) (c :: h)
  | installed {s b h} : Trace s b .installing h → Trace s b .serving h
  | failedInstall {s b h} : Trace s b .installing h → Trace s b .refused h

def complete : List Check := [.authorization, .sourceExit, .commit]

-- The safety claim includes witnesses for rollback and successful installation
-- so it cannot be met by a gate that always rejects a transfer.
def ownership : Prop :=
  (∀ s attempted r h, Trace s attempted r h →
    (attempted = true → s ≠ .resumed) ∧
    (r = .serving → s = .gone ∧ attempted = true ∧ h = complete) ∧
    ¬ (s = .resumed ∧ r = .serving)) ∧
  Trace .resumed false (.checking .commit) [] ∧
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
        step.discriminants = [0, 1, 2] ∧ decision.discriminants = [0, 1, 2, 3] ∧
        ∀ mem, validCallerMemory mem = true →
          ∀ c passed, correct p mem step decision c passed }

end Spec

end
