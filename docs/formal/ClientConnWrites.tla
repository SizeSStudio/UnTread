-------------------------- MODULE ClientConnWrites --------------------------
(*
 * Formal TLA+ Specification of Client Noise NK Connection + Sync/Reset + Offline Write Queue
 * Models: clients/shared/src/conn/{machine,writes}.ts + clients/shared/src/store/store.ts
 *
 * BugMode values:
 *   "fixed"  : All fixes enabled (0 safety & 0 liveness violations)
 *   "bug11a" : #setupTimer cleared before #sync -> stalled sync hangs Connection in "sync" forever
 *   "bug11b" : concurrent reset starts overlapping #sync without syncGen guard -> stale bootstrap overwrites fresh live store
 *   "bug12a" : sensitive write disconnects mid-flight -> stays queued with secret in memory and auto-retries on reconnect
 *   "bug12b" : request() rejects while conn stays live (same liveGen) -> op stays stuck in "queued" forever!
 *)
EXTENDS Naturals, TLC

CONSTANT BugMode

VARIABLES
  connState,      \* "sync" | "live" | "retry"
  syncTimerOn,    \* BOOLEAN (timeout watchdog active during sync)
  sync1Active,    \* BOOLEAN (1st #sync coroutine in flight, bound to seq=1)
  sync2Active,    \* BOOLEAN (2nd #sync coroutine started after reset, bound to seq=2)
  storeSeq,       \* 0 | 1 | 2
  resetSent,      \* BOOLEAN (server emitted reset moving epoch to seq=2)
  liveGen,        \* 1..2
  opState,        \* "none" | "queued" | "sent" | "settling" | "done" | "failed"
  opSensitive,    \* BOOLEAN
  opSecretHeld,   \* BOOLEAN (plaintext secret still retained in op.body)
  opSentGen,      \* 0..2
  syncStalled,    \* BOOLEAN (network blackhole during sync)
  stallDone,      \* BOOLEAN (at most one blackhole stall per trace so reconnect can complete)
  sameGenFailed   \* BOOLEAN (request rejected while still live on same liveGen)

vars == <<connState, syncTimerOn, sync1Active, sync2Active, storeSeq, resetSent,
          liveGen, opState, opSensitive, opSecretHeld, opSentGen, syncStalled, stallDone, sameGenFailed>>

TypeOK ==
  /\ connState \in {"sync", "live", "retry"}
  /\ syncTimerOn \in BOOLEAN
  /\ sync1Active \in BOOLEAN
  /\ sync2Active \in BOOLEAN
  /\ storeSeq \in {0, 1, 2}
  /\ resetSent \in BOOLEAN
  /\ liveGen \in 1..2
  /\ opState \in {"none", "queued", "sent", "settling", "done", "failed"}
  /\ opSensitive \in BOOLEAN
  /\ opSecretHeld \in BOOLEAN
  /\ opSentGen \in 0..2
  /\ syncStalled \in BOOLEAN
  /\ stallDone \in BOOLEAN
  /\ sameGenFailed \in BOOLEAN

Init ==
  /\ connState = "sync"
  /\ syncTimerOn = IF BugMode = "bug11a" THEN FALSE ELSE TRUE
  /\ sync1Active = TRUE
  /\ sync2Active = FALSE
  /\ storeSeq = 0
  /\ resetSent = FALSE
  /\ liveGen = 1
  /\ opState = "none"
  /\ opSensitive = FALSE
  /\ opSecretHeld = FALSE
  /\ opSentGen = 0
  /\ syncStalled = FALSE
  /\ stallDone = FALSE
  /\ sameGenFailed = FALSE

\* ── 1. Sync & Reset interleavings (machine.ts:226-295) ──────────────────────
\* Hub sends reset frame while sync1 is in flight (server epoch moves to 2)
RecvResetDuringSync ==
  /\ connState = "sync"
  /\ sync1Active
  /\ ~resetSent
  /\ ~syncStalled
  /\ resetSent' = TRUE
  /\ storeSeq' = 0
  /\ sync2Active' = TRUE
  /\ syncTimerOn' = IF BugMode = "bug11a" THEN FALSE ELSE TRUE
  /\ UNCHANGED <<connState, sync1Active, liveGen, opState, opSensitive, opSecretHeld, opSentGen, syncStalled, stallDone, sameGenFailed>>

\* Sync2 (newer, seq=2) finishes bootstrap + stream, enters live, and flushes any queued op
Sync2Finish ==
  /\ sync2Active
  /\ ~syncStalled
  /\ sync2Active' = FALSE
  /\ storeSeq' = 2
  /\ connState' = "live"
  /\ syncTimerOn' = FALSE
  /\ IF opState = "queued"
     THEN /\ opState' = "sent"
          /\ opSentGen' = liveGen
     ELSE UNCHANGED <<opState, opSentGen>>
  /\ UNCHANGED <<sync1Active, resetSent, liveGen, opSensitive, opSecretHeld, syncStalled, stallDone, sameGenFailed>>

\* Sync1 (older, seq=1) finishes bootstrap + stream
Sync1Finish ==
  /\ sync1Active
  /\ ~syncStalled
  /\ sync1Active' = FALSE
  /\ IF BugMode = "bug11b"
     THEN \* Buggy: no syncGen check! Overwrites fresher storeSeq=2 with stale seq=1!
       /\ storeSeq' = 1
       /\ connState' = "live"
       /\ syncTimerOn' = FALSE
       /\ IF opState = "queued"
          THEN /\ opState' = "sent"
               /\ opSentGen' = liveGen
          ELSE UNCHANGED <<opState, opSentGen>>
     ELSE \* Fixed: syncGen mismatch (resetSent => sync1 superseded) drops stale response!
       IF resetSent
       THEN UNCHANGED <<storeSeq, connState, syncTimerOn, opState, opSentGen>>
       ELSE /\ storeSeq' = 1
            /\ connState' = "live"
            /\ syncTimerOn' = FALSE
            /\ IF opState = "queued"
               THEN /\ opState' = "sent"
                    /\ opSentGen' = liveGen
               ELSE UNCHANGED <<opState, opSentGen>>
  /\ UNCHANGED <<sync2Active, resetSent, liveGen, opSensitive, opSecretHeld, syncStalled, stallDone, sameGenFailed>>

\* Network stalls during sync (no response ever arrives for bootstrap/stream)
SyncStall ==
  /\ connState = "sync"
  /\ ~syncStalled
  /\ ~stallDone
  /\ syncStalled' = TRUE
  /\ stallDone' = TRUE
  /\ UNCHANGED <<connState, syncTimerOn, sync1Active, sync2Active, storeSeq, resetSent,
                 liveGen, opState, opSensitive, opSecretHeld, opSentGen, sameGenFailed>>

\* Sync timeout watchdog fires -> transitions to retry (only possible when syncTimerOn!)
SyncTimeout ==
  /\ connState = "sync"
  /\ syncStalled
  /\ syncTimerOn
  /\ connState' = "retry"
  /\ syncTimerOn' = FALSE
  /\ sync1Active' = FALSE
  /\ sync2Active' = FALSE
  /\ syncStalled' = FALSE
  /\ UNCHANGED <<storeSeq, resetSent, liveGen, opState, opSensitive, opSecretHeld, opSentGen, stallDone, sameGenFailed>>

\* Reconnect re-enters "sync" (arms watchdog, bumps liveGen up to 2, starts fresh sync coroutine)
ReconnectStartSync ==
  /\ connState = "retry"
  /\ connState' = "sync"
  /\ syncTimerOn' = IF BugMode = "bug11a" THEN FALSE ELSE TRUE
  /\ sync1Active' = ~resetSent
  /\ sync2Active' = resetSent
  /\ liveGen' = IF liveGen < 2 THEN liveGen + 1 ELSE 2
  /\ UNCHANGED <<storeSeq, resetSent, opState, opSensitive, opSecretHeld, opSentGen, syncStalled, stallDone, sameGenFailed>>

\* ── 2. Writes queue, settling & sensitive secret handling (writes.ts) ───────
StartNormalWrite ==
  /\ connState = "live"
  /\ opState = "none"
  /\ opState' = "sent"
  /\ opSensitive' = FALSE
  /\ opSecretHeld' = FALSE
  /\ opSentGen' = liveGen
  /\ UNCHANGED <<connState, syncTimerOn, sync1Active, sync2Active, storeSeq, resetSent, liveGen, syncStalled, stallDone, sameGenFailed>>

StartSensitiveWrite ==
  /\ connState = "live"
  /\ opState = "none"
  /\ opState' = "sent"
  /\ opSensitive' = TRUE
  /\ opSecretHeld' = TRUE
  /\ opSentGen' = liveGen
  /\ UNCHANGED <<connState, syncTimerOn, sync1Active, sync2Active, storeSeq, resetSent, liveGen, syncStalled, stallDone, sameGenFailed>>

\* Socket disconnects while a write is in flight (bounded to liveGen < 2 so reconnect can settle)
DisconnectMidWrite ==
  /\ connState = "live"
  /\ liveGen < 2
  /\ opState = "sent"
  /\ connState' = "retry"
  /\ sync1Active' = FALSE
  /\ sync2Active' = FALSE
  /\ syncTimerOn' = FALSE
  /\ IF opSensitive /\ BugMode # "bug12a"
     THEN \* Fixed: sensitive write fails immediately on disconnect & zeroes body (never queued!)
       /\ opState' = "failed"
       /\ opSecretHeld' = FALSE
     ELSE \* Non-sensitive (or buggy sensitive in bug12a): re-queues for reconnect!
       /\ opState' = "queued"
       /\ UNCHANGED opSecretHeld
  /\ UNCHANGED <<storeSeq, resetSent, liveGen, opSensitive, opSentGen, syncStalled, stallDone, sameGenFailed>>

\* Request rejects (e.g. send throw / timeout) WHILE connection is still live on SAME liveGen!
RejectSameGenWhileLive ==
  /\ connState = "live"
  /\ opState = "sent"
  /\ ~opSensitive
  /\ ~sameGenFailed
  /\ sameGenFailed' = TRUE
  /\ IF BugMode = "bug12b"
     THEN \* Buggy (writes.ts:205-207): sets opState='queued', skips resend because liveGen = sentGen -> stuck forever!
       opState' = "queued"
     ELSE \* Fixed: fail op cleanly (drop overlay, settle promise) when rejected on live conn with same liveGen
       opState' = "failed"
  /\ UNCHANGED <<connState, syncTimerOn, sync1Active, sync2Active, storeSeq, resetSent, liveGen, opSensitive, opSecretHeld, opSentGen, syncStalled, stallDone>>

\* Hub answers the write -> enters "settling" while waiting for stream event / settle timer; secret cleared
WriteAnswer ==
  /\ connState = "live"
  /\ opState = "sent"
  /\ opState' = "settling"
  /\ opSecretHeld' = FALSE
  /\ UNCHANGED <<connState, syncTimerOn, sync1Active, sync2Active, storeSeq, resetSent, liveGen, opSensitive, opSentGen, syncStalled, stallDone, sameGenFailed>>

\* Stream confirms write (or settle watchdog finishes) -> "done"
WriteSettle ==
  /\ connState = "live"
  /\ opState = "settling"
  /\ opState' = "done"
  /\ UNCHANGED <<connState, syncTimerOn, sync1Active, sync2Active, storeSeq, resetSent, liveGen, opSensitive, opSecretHeld, opSentGen, syncStalled, stallDone, sameGenFailed>>

\* Genuine intended terminal state: connection live, no sync in flight, write settled to done/failed
Terminated ==
  /\ connState = "live"
  /\ ~sync1Active
  /\ ~sync2Active
  /\ ~syncStalled
  /\ opState \in {"done", "failed"}
  /\ UNCHANGED vars

Next ==
  \/ RecvResetDuringSync
  \/ Sync2Finish
  \/ Sync1Finish
  \/ SyncStall
  \/ SyncTimeout
  \/ ReconnectStartSync
  \/ StartNormalWrite
  \/ StartSensitiveWrite
  \/ DisconnectMidWrite
  \/ RejectSameGenWhileLive
  \/ WriteAnswer
  \/ WriteSettle
  \/ Terminated

\* Weak fairness on watchdog, reconnect/sync completion & write settlement
Fairness ==
  /\ WF_vars(SyncTimeout)
  /\ WF_vars(ReconnectStartSync)
  /\ WF_vars(Sync1Finish)
  /\ WF_vars(Sync2Finish)
  /\ WF_vars(WriteAnswer)
  /\ WF_vars(WriteSettle)

Spec == Init /\ [][Next]_vars /\ Fairness

\* ── Safety Invariants ───────────────────────────────────────────────────────
\* 1. Store sequence must NEVER regress from a fresher reset bootstrap (seq=2) back to stale seq=1 (BUG-11B)
Inv_NoStaleBootstrapOverwrite ==
  (resetSent /\ connState = "live") => (storeSeq = 2)

\* 2. A stalled sync MUST have an active watchdog timer so it cannot hang forever (BUG-11A)
Inv_SyncStallHasWatchdog ==
  (connState = "sync" /\ syncStalled) => syncTimerOn

\* 3. A sensitive secret write MUST NEVER remain queued offline or retain secret after disconnect (BUG-12A)
Inv_SensitiveNeverQueued ==
  opSensitive => (opState # "queued" /\ (connState = "retry" => ~opSecretHeld))

\* 4. An op MUST NEVER be stranded in "queued" while connection is live on the same liveGen (BUG-12B)
Inv_NoLiveQueuedStranding ==
  (connState = "live" /\ sameGenFailed) => (opState # "queued")

Safety ==
  /\ TypeOK
  /\ Inv_NoStaleBootstrapOverwrite
  /\ Inv_SyncStallHasWatchdog
  /\ Inv_SensitiveNeverQueued
  /\ Inv_NoLiveQueuedStranding

\* ── Temporal Liveness ───────────────────────────────────────────────────────
\* 1. Whenever sync stalls, connection eventually leaves "sync" (recovers to retry)
Liveness_SyncEventuallyExitsStall ==
  []((connState = "sync" /\ syncStalled) => <>(connState # "sync"))

\* 2. Any retry eventually reconnects through sync to live
Liveness_ReconnectReachesLive ==
  []((connState = "retry") => <>(connState = "live"))

\* 3. Any queued/sent/settling write eventually settles to done or failed (catches bug12b & settling hang)
Liveness_WriteEventuallySettles ==
  []((opState \in {"queued", "sent", "settling"}) => <>(opState \in {"done", "failed"}))

=============================================================================
