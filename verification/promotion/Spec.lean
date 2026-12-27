module
prelude
public import Trusted.MirSemantics

@[expose] public section

namespace Spec

-- The locked caller chooses Seal only for an open rolling phase and Promote
-- only for a previously sealed one. All remaining phase pairs map to Refuse.
inductive Stage where
  | refuse | seal | promote

def tag : Stage → Nat
  | .refuse => 0
  | .seal => 1
  | .promote => 2

-- Actions are WrongPhase, PartialWave, InFlight, Unhealthy, WrongOperation,
-- Seal and Promote. Closing admission may precede the final completion.
def required (stage : Stage) (live full idle healthy eligible : Bool) : Nat :=
  match stage with
  | .refuse => 0
  | .seal =>
    if !live then 0 else if !full then 1 else if !healthy then 3 else 5
  | .promote =>
    if !live then 0 else if !full then 1 else if !idle then 2
    else if !healthy then 3 else if !eligible then 4 else 6

inductive Phase where
  | rolling | sealed | pending | other

def stageFor : Phase → Bool → Stage
  | .rolling, false => .seal
  | .sealed, true => .promote
  | _, _ => .refuse

def advance (p : Phase) (transfer live full idle healthy eligible : Bool) : Phase :=
  match required (stageFor p transfer) live full idle healthy eligible with
  | 5 => .sealed
  | 6 => .pending
  | _ => p

-- The host supplies the clock comparison, full wave, in-flight count and
-- health. Eligibility is the result of the Newer rule in identity::decide.
def admission : Prop :=
  (∀ stage live full idle healthy eligible,
    required stage live full idle healthy eligible = 5 →
    stage = .seal ∧ live = true ∧ full = true ∧ healthy = true) ∧
  (∀ stage live full idle healthy eligible,
    required stage live full idle healthy eligible = 6 →
    stage = .promote ∧ live = true ∧ full = true ∧ idle = true ∧
      healthy = true ∧ eligible = true) ∧
  (∀ p transfer, stageFor p transfer = .promote → p = .sealed ∧ transfer = true) ∧
  advance .rolling true true true true true true = .rolling ∧
  advance .rolling false true true false true false = .sealed ∧
  advance .sealed true true true false true true = .sealed ∧
  advance .sealed true true true true true true = .pending

open Trusted.MirAst Trusted.MirSemantics

def request (mem : CallerMemory) (state : EnumTy) (stage : Stage) (live full idle healthy eligible : Bool) : Query :=
  { callerMem := mem, args := [.enumVal state (tag stage), .bool live, .bool full, .bool idle, .bool healthy, .bool eligible] }

def reply (mem : CallerMemory) (decision : EnumTy) (stage : Stage) (live full idle healthy eligible : Bool) : TerminalOut :=
  .returned ⟨.enumVal decision (required stage live full idle healthy eligible), mem⟩

-- Every call terminates with the specified action and unchanged caller memory.
noncomputable def correct (p : Program) (mem : CallerMemory) (state decision : EnumTy)
    (stage : Stage) (live full idle healthy eligible : Bool) : Prop :=
  let entry := entryProgForBody p 0
  let q := request mem state stage live full idle healthy eligible
  let out := reply mem decision stage live full idle healthy eligible
  SatisfiesPostV2 entry q (fun result => result = out) ∧
    (¬ DivergesV2 entry q) ∧ BehaviorV2 entry q out

noncomputable def specs : SpecsV2 :=
  { safety := fun _ _ => True
    property := fun p =>
      admission ∧
      ∃ body state decision tail,
        p.bodies = [body] ∧ body.identity = "rust-path-v1::promotion::decide" ∧
        body.argumentCount = 6 ∧
        body.locals = .enum decision :: .enum state :: .bool :: .bool :: .bool :: .bool :: .bool :: tail ∧
        state.discriminants = [0, 1, 2] ∧ decision.discriminants = [0, 1, 2, 3, 4, 5, 6] ∧
        ∀ mem, validCallerMemory mem = true →
          ∀ stage live full idle healthy eligible, correct p mem state decision stage live full idle healthy eligible }

end Spec

end
