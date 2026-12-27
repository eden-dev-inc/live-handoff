module
prelude
public import Trusted.MirSemantics

@[expose] public section

namespace Spec

-- Derived under the controller lock. The four tags correspond to Mode in Rust.
inductive Mode where
  | source | rolling | paused | closed

def tag : Mode → Nat
  | .source => 0
  | .rolling => 1
  | .paused => 2
  | .closed => 3

-- Busy, Closed, Source, Keep, Candidate. Membership of a named set, a
-- percentage bucket and an authorized group are independent observations.
def required (mode : Mode) (busy named bucket group : Bool) : Nat :=
  if busy then 0 else
    match mode with
    | .closed => 1
    | .source => 2
    | .paused => 3
    | .rolling => if named || bucket || group then 4 else 2

inductive Handler where
  | source | candidate

structure Member where
  current : Handler
  busy : Bool

structure Selection where
  named : Bool
  bucket : Bool
  group : Bool

-- Expiry after sealing is still closed. A shared health pause and a manual
-- pause have the same admission rule. An active request has its own handler.
inductive Policy where
  | ready | rolling | paused | unhealthy | expired | rolledBack | sealed | closed

def mode : Policy → Mode
  | .ready | .expired | .rolledBack => .source
  | .paused | .unhealthy => .paused
  | .rolling => .rolling
  | .sealed | .closed => .closed

def admit (p : Policy) (s : Selection) (m : Member) : Option Handler :=
  match required (mode p) m.busy s.named s.bucket s.group with
  | 2 => some .source
  | 3 => some m.current
  | 4 => some .candidate
  | _ => none

def beginRequest (p : Policy) (s : Selection) (m : Member) : Member :=
  match admit p s m with
  | none => m
  | some h => ⟨h, true⟩

abbrev Clients := Nat → Member

def replace (clients : Clients) (id : Nat) (m : Member) : Clients :=
  fun k => if k = id then m else clients k

-- Observe any one active request up to its own completion. Allow any
-- sequence of shared policy changes, including more than the host permits.
-- Other members can finish, leave or join. All new admissions use required.
inductive During (watched : Nat) (handler : Handler) : Policy → Clients → Prop where
  | start {p} {clients : Clients} : clients watched = Member.mk handler true → During watched handler p clients
  | control {p clients} (next : Policy) :
      During watched handler p clients → During watched handler next clients
  | request {p clients} (id : Nat) (s : Selection) : During watched handler p clients →
      During watched handler p (replace clients id (beginRequest p s (clients id)))
  | other {p clients} (id : Nat) (updated : Member) : watched ≠ id →
      During watched handler p clients → During watched handler p (replace clients id updated)

-- In the witness a named connection reaches the candidate while one slow
-- request is still running on the source. Both survive a shared pause.
def pair (id : Nat) : Member := ⟨.source, id == 0⟩
def target : Selection := ⟨true, false, false⟩
def moved := replace pair 1 (beginRequest .rolling target (pair 1))

def stable : Prop :=
  (∀ p s h, admit p s ⟨h, true⟩ = none) ∧
  (∀ id h p clients, During id h p clients → clients id = ⟨h, true⟩) ∧
  (∀ s h, admit .sealed s ⟨h, false⟩ = none ∧
    admit .unhealthy s ⟨h, false⟩ = some h ∧
    admit .paused s ⟨h, false⟩ = some h ∧
    admit .expired s ⟨h, false⟩ = some .source ∧
    admit .rolledBack s ⟨h, false⟩ = some .source) ∧
  During 0 .source .rolledBack moved ∧ moved 0 = ⟨.source, true⟩ ∧
    moved 1 = ⟨.candidate, true⟩ ∧ During 1 .candidate .rolledBack moved

open Trusted.MirAst Trusted.MirSemantics

def request (mem : CallerMemory) (state : EnumTy) (mode : Mode) (busy named bucket group : Bool) : Query :=
  { callerMem := mem, args := [.enumVal state (tag mode), .bool busy, .bool named, .bool bucket, .bool group] }

def reply (mem : CallerMemory) (decision : EnumTy) (mode : Mode) (busy named bucket group : Bool) : TerminalOut :=
  .returned ⟨.enumVal decision (required mode busy named bucket group), mem⟩

-- Every call terminates with the specified action and unchanged caller memory.
noncomputable def correct (p : Program) (mem : CallerMemory) (state decision : EnumTy)
    (mode : Mode) (busy named bucket group : Bool) : Prop :=
  let entry := entryProgForBody p 0
  let q := request mem state mode busy named bucket group
  let out := reply mem decision mode busy named bucket group
  SatisfiesPostV2 entry q (fun result => result = out) ∧
    (¬ DivergesV2 entry q) ∧ BehaviorV2 entry q out

noncomputable def specs : SpecsV2 :=
  { safety := fun _ _ => True
    property := fun p =>
      stable ∧
      ∃ body state decision tail,
        p.bodies = [body] ∧ body.identity = "rust-path-v1::routing::decide" ∧
        body.argumentCount = 5 ∧
        body.locals = .enum decision :: .enum state :: .bool :: .bool :: .bool :: .bool :: tail ∧
        state.discriminants = [0, 1, 2, 3] ∧ decision.discriminants = [0, 1, 2, 3, 4] ∧
        ∀ mem, validCallerMemory mem = true →
          ∀ mode busy named bucket group, correct p mem state decision mode busy named bucket group }

end Spec

end
