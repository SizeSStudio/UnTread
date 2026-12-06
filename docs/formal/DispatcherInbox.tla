-------------------------- MODULE DispatcherInbox --------------------------
(*
 * Formal TLA+ Specification of Hub Inbox <-> Dispatcher <-> /new Barrier & Pre-Try Crash
 * Models: hub/src/dispatch.ts (#tick, #command /new, #steer, #start, #execute)
 *
 * BugMode values:
 *   "fixed" : All 3 fixes enabled (0 invariant violations, 0 liveness violations, 0 deadlocks)
 *   "bug08a": #steer() ignores pending /new command barrier (id < cmd)
 *   "bug08b": #command(/new) jumps ahead of earlier queued received pre-/new messages (id < cmd) when lane is idle!
 *   "bug09" : #execute pre-try setup throws, dropping #active while leaving inbox='processing' & run='running'
 *)
EXTENDS Naturals, TLC

CONSTANT BugMode

VARIABLES
  gen,            \* sessions.generation (1 or 2)
  activeRun,      \* "none" | "gen1" | "gen2"
  runStatus,      \* "none" | "running" | "done" | "error"
  msg1Status,     \* "received" | "processing" | "done" (id = 1, before /new)
  msgPreStatus,   \* "absent" | "received" | "steered_gen1" | "processing" | "done" (id = 2, BEFORE /new -> legally steerable into gen1!)
  cmdNewStatus,   \* "absent" | "received" | "done" (id = 3, /new barrier)
  msgPostStatus,  \* "absent" | "received" | "steered_gen1" | "processing_gen2" | "done" (id = 4, AFTER /new -> MUST NOT steer into gen1!)
  execPhase       \* "idle" | "pre_try" | "in_try"

vars == <<gen, activeRun, runStatus, msg1Status, msgPreStatus, cmdNewStatus, msgPostStatus, execPhase>>

TypeOK ==
  /\ gen \in {1, 2}
  /\ activeRun \in {"none", "gen1", "gen2"}
  /\ runStatus \in {"none", "running", "done", "error"}
  /\ msg1Status \in {"received", "processing", "done"}
  /\ msgPreStatus \in {"absent", "received", "steered_gen1", "processing", "done"}
  /\ cmdNewStatus \in {"absent", "received", "done"}
  /\ msgPostStatus \in {"absent", "received", "steered_gen1", "processing_gen2", "done"}
  /\ execPhase \in {"idle", "pre_try", "in_try"}

Init ==
  /\ gen = 1
  /\ activeRun = "none"
  /\ runStatus = "none"
  /\ msg1Status = "received"
  /\ msgPreStatus = "absent"
  /\ cmdNewStatus = "absent"
  /\ msgPostStatus = "absent"
  /\ execPhase = "idle"

\* User sends a second message (id = 2) BEFORE /new (id = 3)
UserSendPreNew ==
  /\ cmdNewStatus = "absent"
  /\ msgPreStatus = "absent"
  /\ msgPreStatus' = "received"
  /\ UNCHANGED <<gen, activeRun, runStatus, msg1Status, cmdNewStatus, msgPostStatus, execPhase>>

\* User sends /new (id = 3)
UserSendNew ==
  /\ cmdNewStatus = "absent"
  /\ cmdNewStatus' = "received"
  /\ UNCHANGED <<gen, activeRun, runStatus, msg1Status, msgPreStatus, msgPostStatus, execPhase>>

\* User sends follow-up message (id = 4) AFTER /new (id = 3)
UserSendMsgAfterNew ==
  /\ cmdNewStatus \in {"received", "done"}
  /\ msgPostStatus = "absent"
  /\ msgPostStatus' = "received"
  /\ UNCHANGED <<gen, activeRun, runStatus, msg1Status, msgPreStatus, cmdNewStatus, execPhase>>

\* #start() picks msg1 (id=1 < cmdNew id=3), sets inbox='processing', runs='running', #active='gen1'
StartMsg1 ==
  /\ activeRun = "none"
  /\ msg1Status = "received"
  /\ activeRun' = "gen1"
  /\ runStatus' = "running"
  /\ msg1Status' = "processing"
  /\ execPhase' = "pre_try"
  /\ UNCHANGED <<gen, msgPreStatus, cmdNewStatus, msgPostStatus>>

\* #start() picks msgPre (id=2 < cmdNew id=3) in gen1 if msg1 finished before msgPre was steered
StartMsgPre ==
  /\ activeRun = "none"
  /\ gen = 1
  /\ msg1Status = "done"
  /\ msgPreStatus = "received"
  /\ activeRun' = "gen1"
  /\ runStatus' = "running"
  /\ msgPreStatus' = "processing"
  /\ execPhase' = "pre_try"
  /\ UNCHANGED <<gen, msg1Status, cmdNewStatus, msgPostStatus>>

\* #execute() enters try block normally
EnterTry ==
  /\ execPhase = "pre_try"
  /\ execPhase' = "in_try"
  /\ UNCHANGED <<gen, activeRun, runStatus, msg1Status, msgPreStatus, cmdNewStatus, msgPostStatus>>

\* #execute() throws BEFORE try block (dispatch.ts: replyTurn/issueToken/stream/getBlob)
PreTryThrow ==
  /\ execPhase = "pre_try"
  /\ activeRun # "none"
  /\ IF BugMode = "bug09"
     THEN \* Buggy: .finally() deletes #active, but inbox stays 'processing' & run stays 'running'!
       /\ activeRun' = "none"
       /\ execPhase' = "idle"
       /\ UNCHANGED <<runStatus, msg1Status, msgPreStatus, msgPostStatus, gen, cmdNewStatus>>
     ELSE \* Fixed: entire #execute body wrapped in try/catch -> settles run='error' and inbox='done'
       /\ activeRun' = "none"
       /\ runStatus' = "error"
       /\ msg1Status' = IF msg1Status = "processing" THEN "done" ELSE msg1Status
       /\ msgPreStatus' = IF msgPreStatus = "processing" THEN "done" ELSE msgPreStatus
       /\ msgPostStatus' = IF msgPostStatus = "processing_gen2" THEN "done" ELSE msgPostStatus
       /\ execPhase' = "idle"
       /\ UNCHANGED <<gen, cmdNewStatus>>

\* #steer() while gen1 is active (dispatch.ts:547-570)
\* - msgPre (id = 2 < cmdNew id = 3) is ALWAYS legally steerable into gen1, even if /new is already queued.
\* - msgPost (id = 4 > cmdNew id = 3) MUST be blocked by the /new barrier; only bug08a steers it into gen1.
SteerWhileActive ==
  /\ activeRun = "gen1"
  /\ execPhase = "in_try"
  /\ ( \* Legitimate pre-/new steer (id < cmdNew): reachable in "fixed" mode!
       ( /\ msgPreStatus = "received"
         /\ msgPreStatus' = "steered_gen1"
         /\ UNCHANGED <<gen, activeRun, runStatus, msg1Status, cmdNewStatus, msgPostStatus, execPhase>> )
     \/ \* Post-/new steer attempt: blocked by `AND id < cmd` barrier in fixed mode, allowed in bug08a!
       ( /\ msgPostStatus = "received"
         /\ BugMode = "bug08a"
         /\ msgPostStatus' = "steered_gen1"
         /\ UNCHANGED <<gen, activeRun, runStatus, msg1Status, msgPreStatus, cmdNewStatus, execPhase>> )
     )

\* Normal finish of active run (settles all inbox rows bound to this run_id, including steered msgPre)
FinishRun ==
  /\ activeRun # "none"
  /\ execPhase = "in_try"
  /\ activeRun' = "none"
  /\ runStatus' = "done"
  /\ msg1Status' = IF msg1Status = "processing" THEN "done" ELSE msg1Status
  /\ msgPreStatus' = IF msgPreStatus \in {"processing", "steered_gen1"} THEN "done" ELSE msgPreStatus
  /\ msgPostStatus' = IF msgPostStatus = "processing_gen2" THEN "done" ELSE msgPostStatus
  /\ execPhase' = "idle"
  /\ UNCHANGED <<gen, cmdNewStatus>>

\* #command(/new) runs when lane is idle
ExecuteCmdNew ==
  /\ cmdNewStatus = "received"
  /\ activeRun = "none"
  /\ IF BugMode = "bug08b"
     THEN TRUE \* Buggy: #tick runs commands before #start without checking earlier queued pre-/new messages!
     ELSE /\ msg1Status = "done"
          /\ msgPreStatus \in {"absent", "done"} \* Fixed: wait until ALL earlier inputs (id < cmdNew) finish!
  /\ gen' = 2
  /\ cmdNewStatus' = "done"
  /\ UNCHANGED <<activeRun, runStatus, msg1Status, msgPreStatus, msgPostStatus, execPhase>>

\* #start() picks msgPost in gen2 after /new completed
StartMsgPostInGen2 ==
  /\ activeRun = "none"
  /\ cmdNewStatus = "done"
  /\ gen = 2
  /\ msgPostStatus = "received"
  /\ activeRun' = "gen2"
  /\ runStatus' = "running"
  /\ msgPostStatus' = "processing_gen2"
  /\ execPhase' = "pre_try"
  /\ UNCHANGED <<gen, cmdNewStatus, msg1Status, msgPreStatus>>

\* Genuine intended terminal state: all messages sent and settled after /new rotation
Terminated ==
  /\ activeRun = "none"
  /\ execPhase = "idle"
  /\ msg1Status = "done"
  /\ msgPreStatus \in {"absent", "done"}
  /\ cmdNewStatus = "done"
  /\ msgPostStatus = "done"
  /\ UNCHANGED vars

Next ==
  \/ UserSendPreNew
  \/ UserSendNew
  \/ UserSendMsgAfterNew
  \/ StartMsg1
  \/ StartMsgPre
  \/ EnterTry
  \/ PreTryThrow
  \/ SteerWhileActive
  \/ FinishRun
  \/ ExecuteCmdNew
  \/ StartMsgPostInGen2
  \/ Terminated

Fairness ==
  /\ WF_vars(StartMsg1)
  /\ WF_vars(StartMsgPre)
  /\ WF_vars(EnterTry)
  /\ WF_vars(FinishRun)
  /\ WF_vars(ExecuteCmdNew)
  /\ WF_vars(StartMsgPostInGen2)

Spec == Init /\ [][Next]_vars /\ Fairness

\* ── Safety Invariants ───────────────────────────────────────────────────────
\* A message sent AFTER /new must NEVER be steered into pre-/new session (gen1),
\* AND /new must NEVER jump ahead of earlier queued pre-/new messages (msg1, msgPre)!
Inv_NewBarrierRespected ==
  /\ msgPostStatus # "steered_gen1"
  /\ (cmdNewStatus = "done") => (msg1Status = "done" /\ msgPreStatus \in {"absent", "done"})

\* Whenever #active has no run on this lane, no inbox row may be orphaned in 'processing'/'steered_gen1'
\* and no run row may be orphaned in 'running'!
Inv_NoOrphanProcessing ==
  (activeRun = "none") =>
    /\ runStatus # "running"
    /\ msg1Status # "processing"
    /\ msgPreStatus \notin {"processing", "steered_gen1"}
    /\ msgPostStatus # "processing_gen2"

Safety ==
  /\ TypeOK
  /\ Inv_NewBarrierRespected
  /\ Inv_NoOrphanProcessing

\* ── Temporal Liveness ───────────────────────────────────────────────────────
\* Every received pre-/new message, /new command, and post-/new message eventually completes.
Liveness_AllInputsEventuallyComplete ==
  /\ []((msg1Status = "received") => <>(msg1Status = "done"))
  /\ []((msgPreStatus = "received") => <>(msgPreStatus = "done"))
  /\ []((cmdNewStatus = "received") => <>(cmdNewStatus = "done"))
  /\ []((msgPostStatus = "received") => <>(msgPostStatus = "done"))

=============================================================================
