-------------------------- MODULE ImproveRollback --------------------------
(*
 * Formal TLA+ Specification of Self-Improvement Tier-C Proposal Rollback Loop
 * Models: hub/src/improve/proposals.ts (tick, followC, rollback)
 *
 * BugMode values:
 *   "fixed" : When a revert proposal ends in rejected/expired, mark parent's rollback_failed -> stops infinite loop!
 *   "bug15" : Original proposal stays 'live' with rollback_approval='approved' & rollback_failed=NULL;
 *             closed/expired revert proposal isn't matched by `status IN ('approved','live','kept')` ->
 *             every tick() spawns another duplicate revert proposal & coding task FOREVER!
 *)
EXTENDS Naturals, TLC

CONSTANT BugMode

VARIABLES
  origStatus,       \* "live" | "rolled_back"
  rollbackApproved, \* BOOLEAN (approvals.status = 'approved' for rollback_approval_id)
  rollbackFailed,   \* BOOLEAN (review_json.rollback_failed IS NOT NULL)
  revertStatus,     \* "none" | "approved" | "kept" | "rejected" | "expired"
  revertSpawns      \* 0..3 (number of revert proposals spawned for ONE approved rollback)

vars == <<origStatus, rollbackApproved, rollbackFailed, revertStatus, revertSpawns>>

TypeOK ==
  /\ origStatus \in {"live", "rolled_back"}
  /\ rollbackApproved \in BOOLEAN
  /\ rollbackFailed \in BOOLEAN
  /\ revertStatus \in {"none", "approved", "kept", "rejected", "expired"}
  /\ revertSpawns \in 0..3

Init ==
  /\ origStatus = "live"
  /\ rollbackApproved = TRUE
  /\ rollbackFailed = FALSE
  /\ revertStatus = "none"
  /\ revertSpawns = 0

\* tick() -> rollback() (proposals.ts:279-283, 411-422)
TickSpawnRevert ==
  /\ origStatus = "live"
  /\ rollbackApproved
  /\ ~rollbackFailed
  /\ revertStatus \notin {"approved", "kept"} \* SQL: NOT EXISTS (rollback_of=id AND status IN ('approved','live','kept'))
  /\ revertSpawns < 3
  /\ revertStatus' = "approved"
  /\ revertSpawns' = revertSpawns + 1
  /\ UNCHANGED <<origStatus, rollbackApproved, rollbackFailed>>

\* followC(): revert PR merged -> original becomes rolled_back, revert becomes kept
RevertPrMerged ==
  /\ revertStatus = "approved"
  /\ revertStatus' = "kept"
  /\ origStatus' = "rolled_back"
  /\ UNCHANGED <<rollbackApproved, rollbackFailed, revertSpawns>>

\* followC(): revert PR closed without merge -> revert becomes rejected (proposals.ts:380-385)
\* OR task ends without opening PR -> revert becomes expired (proposals.ts:355-358)
RevertFailedTerminal ==
  /\ revertStatus = "approved"
  /\ revertStatus' \in {"rejected", "expired"}
  /\ IF BugMode = "bug15"
     THEN \* Buggy: does NOT mark parent's review_json.rollback_failed -> next tick() spawns another revert!
       UNCHANGED rollbackFailed
     ELSE \* Fixed: marks parent proposal's review_json.rollback_failed = now() so tick() stops spawning loops!
       rollbackFailed' = TRUE
  /\ UNCHANGED <<origStatus, rollbackApproved, revertSpawns>>

\* Genuine intended terminal states: original rolled back cleanly OR revert failed & parent marked rollback_failed
Terminated ==
  /\ ( (origStatus = "rolled_back" /\ revertStatus = "kept")
       \/ (rollbackFailed /\ revertStatus \in {"rejected", "expired"}) )
  /\ UNCHANGED vars

Next ==
  \/ TickSpawnRevert
  \/ RevertPrMerged
  \/ RevertFailedTerminal
  \/ Terminated

Fairness ==
  /\ WF_vars(TickSpawnRevert)
  /\ WF_vars(RevertPrMerged \/ RevertFailedTerminal)

Spec == Init /\ [][Next]_vars /\ Fairness

\* ── Safety Invariant ────────────────────────────────────────────────────────
\* One approved rollback request must NEVER spawn more than 1 revert proposal/task!
Inv_AtMostOneRevertPerApproval ==
  revertSpawns <= 1

Safety ==
  /\ TypeOK
  /\ Inv_AtMostOneRevertPerApproval

\* ── Temporal Liveness ───────────────────────────────────────────────────────
\* An approved rollback request eventually reaches a clean terminal state (rolled_back or rollback_failed).
Liveness_RollbackEventuallyTerminates ==
  <>( (origStatus = "rolled_back" /\ revertStatus = "kept")
      \/ (rollbackFailed /\ revertStatus \in {"rejected", "expired"}) )

=============================================================================
