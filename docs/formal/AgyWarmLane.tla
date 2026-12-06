---------------------------- MODULE AgyWarmLane ----------------------------
(*
 * Formal TLA+ Specification of Hub Agy-ACP Warm Lane <-> /new Rotation <-> Permission Waiter
 * Models: hub/src/runner/agy-acp.ts (run, #ensureLane, #onPermission, #waitForApproval, #dropLane)
 *
 * BugMode values:
 *   "fixed" : Both fixes enabled (0 invariant violations)
 *   "bug13" : Warm lane ignores empty/changed o.session_ref after /new -> reuses old ACP session & leaks sessionAllow!
 *   "bug14" : run() finally clears lane.turn=null without #wakeLaneWaiters(laneKey) -> waiter & glance card stay parked!
 *)
EXTENDS Naturals, TLC

CONSTANT BugMode

VARIABLES
  dbGen,           \* 1..2 (sessions.generation in SQLite; bumped by /new)
  dbSessionRef,    \* "none" | "s1" | "s2" (sessions.session_ref in SQLite)
  warmExists,      \* BOOLEAN (#lanes.has(laneKey))
  warmSessionId,   \* "none" | "s1" | "s2"
  warmAllowGen,    \* 0 | 1 | 2 (which generation's allow_session is cached on the warm lane)
  turnActive,      \* BOOLEAN (lane.turn # null)
  turnGen,         \* 0..2
  permCardStatus,  \* "none" | "pending" | "approved" | "invalidated"
  waiterParked     \* BOOLEAN (#approvalWaiters has an active waiter on this lane)

vars == <<dbGen, dbSessionRef, warmExists, warmSessionId, warmAllowGen,
          turnActive, turnGen, permCardStatus, waiterParked>>

TypeOK ==
  /\ dbGen \in 1..2
  /\ dbSessionRef \in {"none", "s1", "s2"}
  /\ warmExists \in BOOLEAN
  /\ warmSessionId \in {"none", "s1", "s2"}
  /\ warmAllowGen \in 0..2
  /\ turnActive \in BOOLEAN
  /\ turnGen \in 0..2
  /\ permCardStatus \in {"none", "pending", "approved", "invalidated"}
  /\ waiterParked \in BOOLEAN

Init ==
  /\ dbGen = 1
  /\ dbSessionRef = "none"
  /\ warmExists = FALSE
  /\ warmSessionId = "none"
  /\ warmAllowGen = 0
  /\ turnActive = FALSE
  /\ turnGen = 0
  /\ permCardStatus = "none"
  /\ waiterParked = FALSE

\* Start Turn in gen 1 (creates warm lane s1)
StartTurnGen1 ==
  /\ dbGen = 1
  /\ ~turnActive
  /\ ~warmExists
  /\ warmExists' = TRUE
  /\ warmSessionId' = "s1"
  /\ turnActive' = TRUE
  /\ turnGen' = 1
  /\ UNCHANGED <<dbGen, dbSessionRef, warmAllowGen, permCardStatus, waiterParked>>

\* ACP requests native permission -> creates pending glance card & parks waiter
RequestPermission ==
  /\ turnActive
  /\ permCardStatus = "none"
  /\ ~waiterParked
  /\ permCardStatus' = "pending"
  /\ waiterParked' = TRUE
  /\ UNCHANGED <<dbGen, dbSessionRef, warmExists, warmSessionId, warmAllowGen, turnActive, turnGen>>

\* User approves glance card with allow_session -> wakes waiter & caches sessionAllow for current turnGen
ApproveAllowSession ==
  /\ permCardStatus = "pending"
  /\ waiterParked
  /\ permCardStatus' = "approved"
  /\ waiterParked' = FALSE
  /\ warmAllowGen' = turnGen
  /\ UNCHANGED <<dbGen, dbSessionRef, warmExists, warmSessionId, turnActive, turnGen>>

\* Turn finishes (prompt returns end_turn / cancelled cleanly without dropping warm lane)
FinishTurn ==
  /\ turnActive
  /\ turnActive' = FALSE
  /\ dbSessionRef' = warmSessionId
  /\ IF BugMode = "bug14"
     THEN \* Buggy (agy-acp.ts:591-598): clears lane.turn=null WITHOUT calling #wakeLaneWaiters(laneKey)!
       UNCHANGED <<waiterParked, permCardStatus>>
     ELSE \* Fixed: finally calls #wakeLaneWaiters(laneKey), which immediately voids orphaned pending glance card!
       /\ waiterParked' = FALSE
       /\ permCardStatus' = IF permCardStatus = "pending" THEN "invalidated" ELSE permCardStatus
  /\ UNCHANGED <<dbGen, warmExists, warmSessionId, warmAllowGen, turnGen>>

\* User runs /new between turns (dispatch.ts:353 clears session_ref=NULL, generation++)
CommandNew ==
  /\ ~turnActive
  /\ dbGen = 1
  /\ dbSessionRef = "s1"
  /\ dbGen' = 2
  /\ dbSessionRef' = "none"
  /\ UNCHANGED <<warmExists, warmSessionId, warmAllowGen, turnActive, turnGen, permCardStatus, waiterParked>>

\* Start Turn in gen 2 (o.session_ref = "" because /new cleared it!)
StartTurnGen2 ==
  /\ dbGen = 2
  /\ dbSessionRef = "none"
  /\ ~turnActive
  /\ turnActive' = TRUE
  /\ turnGen' = 2
  /\ permCardStatus' = IF permCardStatus # "pending" THEN "none" ELSE permCardStatus
  /\ IF BugMode = "bug13"
     THEN \* Buggy (agy-acp.ts:466-473, 639): reuses warmExists s1 & retains gen1's warmAllowGen!
       UNCHANGED <<warmExists, warmSessionId, warmAllowGen>>
     ELSE \* Fixed: o.session_ref empty or mismatches warm lane sessionId -> #dropLane & open fresh s2 with clean sessionAllow!
       /\ warmExists' = TRUE
       /\ warmSessionId' = "s2"
       /\ warmAllowGen' = 0
  /\ UNCHANGED <<dbGen, dbSessionRef, waiterParked>>

\* Genuine intended terminal state: gen 2 turn finished cleanly with no parked waiter or pending card
Terminated ==
  /\ dbGen = 2
  /\ turnGen = 2
  /\ ~turnActive
  /\ dbSessionRef = warmSessionId
  /\ ~waiterParked
  /\ permCardStatus # "pending"
  /\ UNCHANGED vars

Next ==
  \/ StartTurnGen1
  \/ RequestPermission
  \/ ApproveAllowSession
  \/ FinishTurn
  \/ CommandNew
  \/ StartTurnGen2
  \/ Terminated

Fairness ==
  /\ WF_vars(StartTurnGen1)
  /\ WF_vars(FinishTurn)
  /\ WF_vars(CommandNew)
  /\ WF_vars(StartTurnGen2)

Spec == Init /\ [][Next]_vars /\ Fairness

\* ── Safety Invariants ───────────────────────────────────────────────────────
\* 1. After /new (turnGen = 2), MUST NOT reuse old session s1 or leak gen1's sessionAllow! (BUG-13)
Inv_NewSessionIsolated ==
  (turnGen = 2) => (warmSessionId # "s1" /\ warmAllowGen # 1)

\* 2. Once a turn has finished (~turnActive), NO permission waiter may remain parked and NO glance card orphaned! (BUG-14)
Inv_NoOrphanPermissionWaiter ==
  (~turnActive) => (~waiterParked /\ permCardStatus # "pending")

Safety ==
  /\ TypeOK
  /\ Inv_NewSessionIsolated
  /\ Inv_NoOrphanPermissionWaiter

\* ── Temporal Liveness ───────────────────────────────────────────────────────
\* Any parked permission waiter eventually wakes & resolves, and /new rotation eventually completes cleanly on s2.
Liveness_WaiterAndRotation ==
  /\ [](waiterParked => <>(~waiterParked /\ permCardStatus # "pending"))
  /\ <>(dbGen = 2 /\ turnGen = 2 /\ ~turnActive /\ warmSessionId = "s2")

=============================================================================
